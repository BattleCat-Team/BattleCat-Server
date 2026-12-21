//! This PC's game traffic with other PCs. One public UDP socket carries every path. A game playing elsewhere
//! talks to the local tunnel port, which stands for the host; on the host's PC every remote player gets a
//! local socket that stands for them in front of the game server.

use std::collections::{HashMap, VecDeque};
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Context;
use serde_json::json;
use tokio::net::UdpSocket;
use tokio::sync::mpsc::{Receiver, Sender, UnboundedReceiver, UnboundedSender, channel, unbounded_channel};
use tokio::task::JoinHandle;

use super::frames::{self, BOUND, DATA, HEADER, PROBE, PathId, Role};
use super::path::{Path, Route, State};
use super::stun::{self, Nat};
use crate::eventlog::EventLog;

const TICK: Duration = Duration::from_millis(20);
const SOCKET_BUFFER: usize = 4 << 20;
const MAX_DATAGRAM: usize = 2048;
/// The game's first packets wait this long for the path to the host to come up.
const HOLD: Duration = Duration::from_secs(3);
const HELD_PACKETS: usize = 64;
/// Game traffic keeps its router mapping; an idle PC asks for its address often enough to keep one too.
const STUN_REFRESH: Duration = Duration::from_secs(20);
const STUN_RETRY: Duration = Duration::from_millis(250);
const STUN_TRIES: u32 = 8;
/// The game opens a new connection per world; packets of the closing one must not redirect the new one's.
const GAME_SOCKET_SWITCH: Duration = Duration::from_secs(1);

pub enum Command {
    Open { path: PathId, key: [u8; 32], role: Role, addresses: Vec<SocketAddr> },
    /// The path carries a match's traffic from now on.
    Use(PathId),
    Relay(PathId),
    Close(PathId),
    StunServers(Vec<SocketAddr>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Connectivity {
    pub nat: Nat,
    /// This PC's public addresses.
    pub addresses: Vec<SocketAddr>,
    /// Its addresses inside the home network.
    pub local: Vec<SocketAddr>,
}

pub enum Event {
    Path { path: PathId, state: State, trip: Option<Duration> },
    Connectivity(Connectivity),
}

/// The public socket. With BATTLECAT_P2P_TEST_NAT every datagram goes through a simulated router instead
/// (tools/nat-simulator.cjs), prefixed with the address it is for or from.
enum PublicSocket {
    Plain(UdpSocket),
    Simulated(UdpSocket, SocketAddr),
}

const TEST_PREFIX: usize = 6;

impl PublicSocket {
    async fn bind(test_nat: Option<SocketAddr>) -> anyhow::Result<Self> {
        let address = if test_nat.is_some() { Ipv4Addr::LOCALHOST } else { Ipv4Addr::UNSPECIFIED };
        let socket = buffered(UdpSocket::bind((address, 0)).await.context("open the game's UDP port")?);
        Ok(match test_nat { Some(nat) => Self::Simulated(socket, nat), None => Self::Plain(socket) })
    }

    fn port(&self) -> u16 {
        let (Self::Plain(socket) | Self::Simulated(socket, _)) = self;
        socket.local_addr().map_or(0, |address| address.port())
    }

    async fn send(&self, frame: &[u8], to: SocketAddr) {
        // A lost datagram is QUIC's business; an unreachable address is the path's.
        match self {
            Self::Plain(socket) => { let _ = socket.send_to(frame, to).await; }
            Self::Simulated(socket, nat) => {
                let SocketAddr::V4(to) = to else { return };
                let mut wrapped = Vec::with_capacity(TEST_PREFIX + frame.len());
                wrapped.extend_from_slice(&to.ip().octets());
                wrapped.extend_from_slice(&to.port().to_be_bytes());
                wrapped.extend_from_slice(frame);
                let _ = socket.send_to(&wrapped, nat).await;
            }
        }
    }

    async fn receive(&self, buffer: &mut [u8]) -> (std::ops::Range<usize>, SocketAddr) {
        loop {
            let (Self::Plain(socket) | Self::Simulated(socket, _)) = self;
            let Ok((length, from)) = socket.recv_from(buffer).await else {
                // Windows reports an earlier send to a closed port here.
                tokio::task::yield_now().await;
                continue;
            };
            match self {
                Self::Plain(_) => return (0..length, from),
                Self::Simulated(_, nat) if from == *nat && length > TEST_PREFIX => {
                    let octets: [u8; 4] = buffer[..4].try_into().expect("4 bytes");
                    return (TEST_PREFIX..length, SocketAddr::from((octets, u16::from_be_bytes([buffer[4], buffer[5]]))));
                }
                Self::Simulated(..) => {}
            }
        }
    }
}

fn buffered(socket: UdpSocket) -> UdpSocket {
    let options = socket2::SockRef::from(&socket);
    let _ = options.set_recv_buffer_size(SOCKET_BUFFER);
    let _ = options.set_send_buffer_size(SOCKET_BUFFER);
    socket
}

/// The addresses this PC has on its own network, found without sending anything.
fn local_addresses(port: u16) -> Vec<SocketAddr> {
    ["192.0.2.1:9", "10.255.255.255:9", "192.168.255.255:9"].iter().filter_map(|to| {
        let socket = std::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
        socket.connect(to).ok()?;
        Some(SocketAddr::new(socket.local_addr().ok()?.ip(), port)).filter(|address| !address.ip().is_unspecified())
    }).fold(Vec::new(), |mut known, address| { if !known.contains(&address) { known.push(address); } known })
}

struct StunServer {
    address: SocketAddr,
    transaction: stun::Transaction,
    tries: u32,
    next: Instant,
    seen: Option<SocketAddr>,
}

struct HostSide {
    socket: Arc<UdpSocket>,
    reader: JoinHandle<()>,
}

impl Drop for HostSide {
    fn drop(&mut self) { self.reader.abort(); }
}

/// The game on this PC, as the tunnel sees it.
#[derive(Default)]
struct Game {
    address: Option<(SocketAddr, Instant)>,
    path: Option<PathId>,
    held: VecDeque<(Instant, Vec<u8>)>,
}

pub struct Network {
    public: PublicSocket,
    tunnel: UdpSocket,
    game_server: SocketAddr,
    /// The relay is the server's first UDP port.
    relay: SocketAddr,
    paths: HashMap<PathId, Path>,
    used: HashMap<PathId, Option<HostSide>>,
    game: Game,
    stun: Vec<StunServer>,
    local: Vec<SocketAddr>,
    told: Option<Connectivity>,
    from_server: (Sender<(PathId, Vec<u8>)>, Receiver<(PathId, Vec<u8>)>),
    commands: UnboundedReceiver<Command>,
    events: UnboundedSender<Event>,
    log: EventLog,
}

pub struct Handle {
    pub tunnel_port: u16,
    pub commands: UnboundedSender<Command>,
    pub events: UnboundedReceiver<Event>,
}

impl Network {
    /// `server` is the match service's address; it answers STUN on that UDP port and the next.
    pub async fn start(server: SocketAddr, game_server: SocketAddr, test_nat: Option<SocketAddr>, log: EventLog) -> anyhow::Result<Handle> {
        let public = PublicSocket::bind(test_nat).await?;
        let tunnel = buffered(UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.context("open the tunnel port")?);
        let tunnel_port = tunnel.local_addr()?.port();
        let local = if test_nat.is_some() { Vec::new() } else { local_addresses(public.port()) };
        let (command_sender, commands) = unbounded_channel();
        let (events, event_receiver) = unbounded_channel();
        let mut network = Self { public, tunnel, game_server, relay: server, paths: HashMap::new(), used: HashMap::new(), game: Game::default(),
            stun: Vec::new(), local, told: None, from_server: channel(4096), commands, events, log };
        network.add_stun_servers(&[server, SocketAddr::new(server.ip(), server.port() + 1)]);
        tokio::spawn(network.run());
        Ok(Handle { tunnel_port, commands: command_sender, events: event_receiver })
    }

    async fn run(mut self) {
        let mut ticks = tokio::time::interval(TICK);
        ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let (mut outside, mut inside) = (vec![0; MAX_DATAGRAM], vec![0; MAX_DATAGRAM]);
        loop {
            tokio::select! {
                (range, from) = self.public.receive(&mut outside) => self.on_public(&outside[range], from).await,
                received = self.tunnel.recv_from(&mut inside) => match received {
                    Ok((length, from)) => self.on_game(&inside[..length], from).await,
                    Err(_) => tokio::task::yield_now().await,
                },
                Some((path, packet)) = self.from_server.1.recv() => self.send_data(&path, &packet).await,
                command = self.commands.recv() => match command {
                    Some(command) => self.on_command(command).await,
                    None => return,
                },
                _ = ticks.tick() => self.on_tick().await,
            }
        }
    }

    async fn send(&self, path: &PathId, route: Route, frame: &[u8]) {
        match route {
            Route::Direct(address) => self.public.send(frame, address).await,
            // Data and relay requests already carry the path; a probe travels as data.
            Route::Relay if frame[0] == PROBE => self.public.send(&frames::data(path, frame), self.relay).await,
            Route::Relay => self.public.send(frame, self.relay).await,
        }
    }

    async fn send_data(&self, path: &PathId, packet: &[u8]) {
        if let Some(route) = self.paths.get(path).and_then(|path| path.route(Instant::now())) {
            self.send(path, route, &frames::data(path, packet)).await;
        }
    }

    async fn on_public(&mut self, datagram: &[u8], from: SocketAddr) {
        if let Some((kind, id)) = frames::path_of(datagram) {
            let now = Instant::now();
            let Some(path) = self.paths.get_mut(&id) else { return };
            let route = if from == self.relay { Route::Relay } else { Route::Direct(from) };
            let payload = &datagram[HEADER..];
            match kind {
                BOUND if route == Route::Relay => path.on_bound(now),
                PROBE => if let Some(answer) = path.on_probe(route, datagram, now) { self.send(&id, route, &answer).await },
                DATA if route == Route::Relay && payload.first() == Some(&PROBE) =>
                    if let Some(answer) = path.on_probe(route, payload, now) { self.send(&id, route, &answer).await },
                DATA if path.accepts(route) => self.deliver(&id, payload).await,
                _ => {}
            }
        } else if let Some((transaction, seen)) = stun::answer(datagram)
            && let Some(server) = self.stun.iter_mut().find(|server| server.transaction == transaction) {
            server.seen = Some(seen);
            (server.tries, server.next) = (0, Instant::now() + STUN_REFRESH);
            self.tell_connectivity();
        }
    }

    async fn deliver(&self, id: &PathId, packet: &[u8]) {
        match self.used.get(id) {
            Some(Some(side)) => { let _ = side.socket.send(packet).await; }
            Some(None) if self.game.path == Some(*id) => if let Some((address, _)) = self.game.address {
                let _ = self.tunnel.send_to(packet, address).await;
            },
            _ => {}
        }
    }

    /// A packet from the game for the host of its match.
    async fn on_game(&mut self, packet: &[u8], from: SocketAddr) {
        let now = Instant::now();
        let opens = packet.first().is_some_and(|byte| byte & 0x80 != 0);
        match &mut self.game.address {
            Some((address, heard)) if *address == from => *heard = now,
            Some((_, heard)) if !opens && now.duration_since(*heard) < GAME_SOCKET_SWITCH => {}
            address => *address = Some((from, now)),
        }
        let route = self.game.path.filter(|path| self.paths.get(path).is_some_and(|path| path.route(now).is_some()));
        match route {
            Some(path) => self.send_data(&path, packet).await,
            None => {
                if self.game.held.len() >= HELD_PACKETS { self.game.held.pop_front(); }
                self.game.held.push_back((now, packet.to_vec()));
            }
        }
    }

    async fn on_command(&mut self, command: Command) {
        let now = Instant::now();
        match command {
            Command::Open { path: id, key, role, addresses } => {
                let seed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |time| time.as_micros() as u64);
                self.log.event("path-opened", json!({"path": crate::wire::hex::encode(&id), "role": format!("{role:?}").to_lowercase(),
                    "addresses": addresses.len()}));
                self.paths.insert(id, Path::new(id, &key, role, addresses, seed, now));
            }
            Command::Use(id) => {
                let Some(path) = self.paths.get(&id) else { return };
                if self.used.contains_key(&id) { return; }
                let side = match path.role {
                    Role::Member => {
                        self.game.path = Some(id);
                        None
                    }
                    Role::Host => match self.stand_in(id).await {
                        Ok(side) => Some(side),
                        Err(error) => { self.log.event("path-failed", json!({"error": format!("{error:#}")})); return }
                    },
                };
                self.used.insert(id, side);
            }
            Command::Relay(id) => if let Some(path) = self.paths.get_mut(&id) { path.allow_relay(now) },
            Command::Close(id) => {
                self.paths.remove(&id);
                self.used.remove(&id);
                if self.game.path == Some(id) { self.game.path = None; }
                self.log.event("path-closed", json!({"path": crate::wire::hex::encode(&id)}));
            }
            Command::StunServers(servers) => self.add_stun_servers(&servers),
        }
        self.on_tick().await;
    }

    /// The local socket that stands for a remote player in front of the game server.
    async fn stand_in(&self, id: PathId) -> anyhow::Result<HostSide> {
        let socket = Arc::new(buffered(UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await?));
        socket.connect(self.game_server).await?;
        let (reading, packets) = (socket.clone(), self.from_server.0.clone());
        let reader = tokio::spawn(async move {
            let mut buffer = vec![0; MAX_DATAGRAM];
            loop {
                match reading.recv(&mut buffer).await {
                    // A full queue drops packets like a busy network; QUIC sends them again.
                    Ok(length) => { let _ = packets.try_send((id, buffer[..length].to_vec())); }
                    Err(_) => tokio::time::sleep(Duration::from_millis(5)).await,
                }
            }
        });
        Ok(HostSide { socket, reader })
    }

    async fn on_tick(&mut self) {
        let now = Instant::now();
        let mut outgoing = Vec::new();
        for (id, path) in &mut self.paths {
            outgoing.extend(path.on_tick(now).into_iter().map(|(route, frame)| (*id, route, frame)));
            if let Some(state) = path.report(now) {
                let trip = path.trip(now);
                self.log.event("path-state", json!({"path": crate::wire::hex::encode(id), "state": state.name(),
                    "milliseconds": trip.map(|trip| trip.as_secs_f64() * 1000.0)}));
                let _ = self.events.send(Event::Path { path: *id, state, trip });
            }
        }
        for (id, route, frame) in outgoing { self.send(&id, route, &frame).await; }

        while self.game.held.front().is_some_and(|(at, _)| now.duration_since(*at) > HOLD) { self.game.held.pop_front(); }
        if !self.game.held.is_empty() && let Some(id) = self.game.path
            && self.paths.get(&id).is_some_and(|path| path.route(now).is_some()) {
            for (_, packet) in std::mem::take(&mut self.game.held) { self.send_data(&id, &packet).await; }
        }

        let mut requests = Vec::new();
        for server in &mut self.stun {
            if server.next > now { continue; }
            server.tries += 1;
            if server.tries > STUN_TRIES { server.seen = None; }
            server.next = now + if server.tries > STUN_TRIES { STUN_REFRESH } else { STUN_RETRY * server.tries.min(4) };
            requests.push((server.address, stun::request(&server.transaction)));
        }
        for (address, request) in requests { self.public.send(&request, address).await; }
        self.tell_connectivity();
    }

    fn add_stun_servers(&mut self, servers: &[SocketAddr]) {
        for &address in servers {
            if self.stun.iter().any(|known| known.address == address) { continue; }
            let mut transaction = [0; 12];
            ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut transaction).expect("the system random source");
            self.stun.push(StunServer { address, transaction, tries: 0, next: Instant::now(), seen: None });
        }
    }

    /// Reports this PC's addresses once every server answered or was given up on, and whenever they change.
    fn tell_connectivity(&mut self) {
        if self.stun.iter().any(|server| server.seen.is_none() && server.tries <= STUN_TRIES) { return; }
        let seen: Vec<_> = self.stun.iter().filter_map(|server| server.seen).collect();
        let mut addresses = seen.clone();
        addresses.sort();
        addresses.dedup();
        let connectivity = Connectivity { nat: Nat::classify(&seen, &self.local), addresses, local: self.local.clone() };
        if self.told.as_ref() == Some(&connectivity) { return; }
        self.log.event("connectivity", json!({"nat": connectivity.nat.name(), "addresses": connectivity.addresses.len()}));
        self.told = Some(connectivity.clone());
        let _ = self.events.send(Event::Connectivity(connectivity));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn log(name: &str) -> EventLog {
        EventLog::open(&std::env::temp_dir().join(format!("battlecat-peer-test-{}-{name}", std::process::id()))).unwrap()
    }

    /// The server's UDP side: STUN on two ports and a relay without places or limits.
    async fn service() -> SocketAddr {
        let (first, second) = loop {
            let first = UdpSocket::bind("127.0.0.1:0").await.unwrap();
            let next = first.local_addr().unwrap().port().wrapping_add(1);
            if let Ok(second) = UdpSocket::bind(("127.0.0.1", next)).await { break (first, second); }
        };
        let address = first.local_addr().unwrap();
        for (socket, relays) in [(first, true), (second, false)] {
            tokio::spawn(async move {
                let mut buffer = [0; 2048];
                let mut sides: HashMap<PathId, [Option<SocketAddr>; 2]> = HashMap::new();
                loop {
                    let Ok((length, from)) = socket.recv_from(&mut buffer).await else { continue };
                    let message = &buffer[..length];
                    if message[0] == 0 {
                        let SocketAddr::V4(v4) = from else { continue };
                        let mut answer = vec![1, 1, 0, 12];
                        answer.extend_from_slice(&message[4..20]);
                        answer.extend_from_slice(&[0, 1, 0, 8, 0, 1]);
                        answer.extend_from_slice(&v4.port().to_be_bytes());
                        answer.extend_from_slice(&v4.ip().octets());
                        let _ = socket.send_to(&answer, from).await;
                    } else if relays {
                        let id: PathId = message[1..9].try_into().unwrap();
                        let sides = sides.entry(id).or_default();
                        if message[0] == frames::BIND {
                            sides[usize::from(message[9])] = Some(from);
                            let mut bound = vec![BOUND];
                            bound.extend_from_slice(&message[1..10]);
                            let _ = socket.send_to(&bound, from).await;
                        } else if let Some(side) = sides.iter().position(|side| *side == Some(from)) && let Some(to) = sides[1 - side] {
                            let _ = socket.send_to(message, to).await;
                        }
                    }
                }
            });
        }
        address
    }

    /// A game server that answers every packet in capitals.
    async fn echo() -> SocketAddr {
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let address = socket.local_addr().unwrap();
        tokio::spawn(async move {
            let mut buffer = [0; 2048];
            loop {
                let Ok((length, from)) = socket.recv_from(&mut buffer).await else { continue };
                let _ = socket.send_to(&buffer[..length].to_ascii_uppercase(), from).await;
            }
        });
        address
    }

    async fn connectivity(handle: &mut Handle) -> Connectivity {
        loop {
            match tokio::time::timeout(Duration::from_secs(5), handle.events.recv()).await.unwrap().unwrap() {
                Event::Connectivity(connectivity) => return connectivity,
                Event::Path { .. } => {}
            }
        }
    }

    async fn until(handle: &mut Handle, wanted: State) {
        loop {
            if let Event::Path { state, .. } = tokio::time::timeout(Duration::from_secs(8), handle.events.recv()).await.unwrap().unwrap()
                && state == wanted { return; }
        }
    }

    #[tokio::test]
    async fn a_game_reaches_the_hosts_game_server_through_the_tunnel() {
        let (server, game_server) = (service().await, echo().await);
        let mut host = Network::start(server, game_server, None, log("host")).await.unwrap();
        let mut member = Network::start(server, "127.0.0.1:9".parse().unwrap(), None, log("member")).await.unwrap();
        let (host_net, member_net) = (connectivity(&mut host).await, connectivity(&mut member).await);
        assert_eq!(host_net.addresses.len(), 1);
        let game = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        game.connect(("127.0.0.1", member.tunnel_port)).await.unwrap();

        // The game may be faster than the path: its first packet waits in the tunnel.
        let (id, key) = ([7; 8], [3; 32]);
        for (handle, role, other) in [(&member, Role::Member, &host_net), (&host, Role::Host, &member_net)] {
            handle.commands.send(Command::Open { path: id, key, role, addresses: other.addresses.clone() }).ok().unwrap();
            handle.commands.send(Command::Use(id)).ok().unwrap();
        }
        game.send(b"\xc0hello").await.unwrap();
        let mut buffer = [0; 64];
        let length = tokio::time::timeout(Duration::from_secs(2), game.recv(&mut buffer)).await.unwrap().unwrap();
        assert_eq!(&buffer[..length], b"\xc0HELLO");
        until(&mut member, State::Direct).await;
        until(&mut host, State::Direct).await;
        game.send(b"again").await.unwrap();
        let length = tokio::time::timeout(Duration::from_secs(2), game.recv(&mut buffer)).await.unwrap().unwrap();
        assert_eq!(&buffer[..length], b"AGAIN");

        member.commands.send(Command::Close(id)).ok().unwrap();
        host.commands.send(Command::Close(id)).ok().unwrap();
        game.send(b"closed").await.unwrap();
        assert!(tokio::time::timeout(Duration::from_millis(300), game.recv(&mut buffer)).await.is_err());
    }

    #[tokio::test]
    async fn without_a_direct_route_the_relay_carries_the_game() {
        let (server, game_server) = (service().await, echo().await);
        let mut host = Network::start(server, game_server, None, log("relay-host")).await.unwrap();
        let mut member = Network::start(server, "127.0.0.1:9".parse().unwrap(), None, log("relay-member")).await.unwrap();
        let (id, key) = ([8; 8], [3; 32]);
        // Neither PC is told where the other is, as if every punch failed.
        for (handle, role) in [(&member, Role::Member), (&host, Role::Host)] {
            handle.commands.send(Command::Open { path: id, key, role, addresses: Vec::new() }).ok().unwrap();
            handle.commands.send(Command::Use(id)).ok().unwrap();
            handle.commands.send(Command::Relay(id)).ok().unwrap();
        }
        until(&mut member, State::Relay).await;
        until(&mut host, State::Relay).await;
        let game = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        game.connect(("127.0.0.1", member.tunnel_port)).await.unwrap();
        game.send(b"relayed").await.unwrap();
        let mut buffer = [0; 64];
        let length = tokio::time::timeout(Duration::from_secs(2), game.recv(&mut buffer)).await.unwrap().unwrap();
        assert_eq!(&buffer[..length], b"RELAYED");
    }
}
