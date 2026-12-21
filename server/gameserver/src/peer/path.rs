//! One path to another player's PC: punches through both routers, measures the round trip, and falls back to
//! the server's relay. It holds no socket, so its timing can be tested.

use std::collections::VecDeque;
use std::net::SocketAddr;
use std::time::{Duration, Instant};

use super::frames::{Kind, PathId, PathKey, Probe, Role};

/// Both PCs send to every address of the other at once, so each router sees its own side send first.
const PUNCH_INTERVAL: Duration = Duration::from_millis(100);
const PUNCH_TIME: Duration = Duration::from_secs(4);
const KEEPALIVE: Duration = Duration::from_secs(1);
/// A path without a direct route keeps looking for one, less and less often.
const RETRY_LATER: Duration = Duration::from_secs(5);
const RETRY_SOON_TIME: Duration = Duration::from_secs(60);
/// The game gives up on its server after five silent seconds, so a dead route is left well before that.
const DEAD_AFTER: Duration = Duration::from_millis(2500);
const BIND_INTERVAL: Duration = Duration::from_millis(250);
const BIND_REFRESH: Duration = Duration::from_secs(10);
const REPORT_INTERVAL: Duration = Duration::from_secs(5);
/// Round trips measured quickly before the first report that the server compares hosts with.
const QUICK_SAMPLES: u32 = 4;
const MAX_ADDRESSES: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    Direct(SocketAddr),
    Relay,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Probing,
    Direct,
    Relay,
    Lost,
}

impl State {
    pub fn name(self) -> &'static str {
        match self { State::Probing => "probing", State::Direct => "direct", State::Relay => "relay", State::Lost => "lost" }
    }
}

/// A route that answered.
#[derive(Debug, Clone, Copy)]
struct Alive {
    route: Route,
    trip: Duration,
    samples: u32,
    heard: Instant,
}

impl Alive {
    fn current(this: &Option<Self>, now: Instant) -> Option<&Self> {
        this.as_ref().filter(|alive| now.duration_since(alive.heard) < DEAD_AFTER)
    }

    fn sampled(previous: Option<Self>, route: Route, trip: Duration, heard: Instant) -> Self {
        match previous.filter(|previous| previous.route == route) {
            Some(Alive { trip: average, samples, .. }) => Self { route, trip: (average * 3 + trip) / 4, samples: samples + 1, heard },
            None => Self { route, trip, samples: 1, heard },
        }
    }
}

struct Sent {
    transaction: u64,
    route: Route,
    at: Instant,
}

/// What to send now, and over which route. Frames for `Route::Relay` still need the relay's data header.
pub type Outgoing = Vec<(Route, Vec<u8>)>;

pub struct Path {
    pub id: PathId,
    pub role: Role,
    key: PathKey,
    /// Addresses the other PC may have: those the server named and those its probes came from.
    addresses: Vec<SocketAddr>,
    opened: Instant,
    probe_at: Instant,
    direct: Option<Alive>,
    relayed: Option<Alive>,
    /// The relay may be used; when to ask it (again) for a place.
    bind_at: Option<Instant>,
    bound: bool,
    binds: u64,
    sent: VecDeque<Sent>,
    transactions: u64,
    reported: Option<(State, Instant, bool)>,
}

impl Path {
    /// `seed` makes transactions unpredictable and lets bind counters grow across restarts.
    pub fn new(id: PathId, key: &[u8; 32], role: Role, addresses: Vec<SocketAddr>, seed: u64, now: Instant) -> Self {
        Self { id, role, key: PathKey::new(key), addresses, opened: now, probe_at: now, direct: None, relayed: None, bind_at: None,
            bound: false, binds: seed, sent: VecDeque::new(), transactions: seed.rotate_left(32), reported: None }
    }

    /// The server lets this path use its relay.
    pub fn allow_relay(&mut self, now: Instant) {
        self.bind_at.get_or_insert(now);
    }

    pub fn on_bound(&mut self, now: Instant) {
        if self.bind_at.is_none() { return; }
        self.bind_at = Some(now + BIND_REFRESH);
        if !self.bound { self.probe_at = now; }
        self.bound = true;
    }

    pub fn state(&self, now: Instant) -> State {
        if Alive::current(&self.direct, now).is_some() { State::Direct }
        else if Alive::current(&self.relayed, now).is_some() { State::Relay }
        else if self.direct.is_some() || self.relayed.is_some() || now.duration_since(self.opened) >= PUNCH_TIME { State::Lost }
        else { State::Probing }
    }

    /// Where game traffic goes: the direct route while it answers, then the relay, then the last one that did.
    pub fn route(&self, now: Instant) -> Option<Route> {
        Alive::current(&self.direct, now).or_else(|| Alive::current(&self.relayed, now))
            .or(self.relayed.as_ref().filter(|_| self.bound)).or(self.direct.as_ref()).map(|alive| alive.route)
    }

    pub fn trip(&self, now: Instant) -> Option<Duration> {
        Alive::current(&self.direct, now).or_else(|| Alive::current(&self.relayed, now)).map(|alive| alive.trip)
    }

    /// Whether data from `from` belongs to this path: only an address that proved it knows the key.
    pub fn accepts(&self, from: Route) -> bool {
        match from { Route::Relay => self.bound, Route::Direct(address) => self.addresses.contains(&address) }
    }

    /// Handles a probe; the answer to a ping goes back the way it came.
    pub fn on_probe(&mut self, from: Route, frame: &[u8], now: Instant) -> Option<Vec<u8>> {
        let probe = self.key.read_probe(frame)?;
        if probe.role == self.role { return None; }
        match probe.kind {
            Kind::Ping => {
                if let Route::Direct(address) = from && !self.addresses.contains(&address) {
                    // Its router shows a different port here than to the server.
                    if self.addresses.len() >= MAX_ADDRESSES { self.addresses.remove(0); }
                    self.addresses.push(address);
                    if Alive::current(&self.direct, now).is_none() { self.probe_at = now; }
                }
                Some(self.key.probe(&self.id, Probe { kind: Kind::Pong, role: self.role, transaction: probe.transaction }))
            }
            Kind::Pong => {
                let index = self.sent.iter().position(|sent| sent.transaction == probe.transaction && sent.route == from)?;
                let trip = now.duration_since(self.sent.remove(index).expect("found above").at);
                match from {
                    Route::Relay => self.relayed = Some(Alive::sampled(self.relayed, from, trip, now)),
                    Route::Direct(_) => {
                        let better = Alive::current(&self.direct, now)
                            .is_none_or(|current| current.route == from || trip < current.trip * 3 / 4);
                        if better { self.direct = Some(Alive::sampled(self.direct, from, trip, now)); }
                    }
                }
                None
            }
        }
    }

    pub fn on_tick(&mut self, now: Instant) -> Outgoing {
        let mut outgoing = Vec::new();
        if self.bind_at.is_some_and(|at| at <= now) {
            self.binds += 1;
            self.bind_at = Some(now + BIND_INTERVAL);
            outgoing.push((Route::Relay, self.key.bind(&self.id, self.role, self.binds)));
        }
        if self.probe_at > now { return outgoing; }
        let age = now.duration_since(self.opened);
        let direct = Alive::current(&self.direct, now).copied();
        let mut routes: Vec<Route> = match direct {
            Some(alive) => vec![alive.route],
            None => self.addresses.iter().copied().map(Route::Direct).collect(),
        };
        if self.bound { routes.push(Route::Relay); }
        for route in routes {
            self.transactions = self.transactions.wrapping_add(0x9e37_79b9_7f4a_7c15);
            self.sent.push_back(Sent { transaction: self.transactions, route, at: now });
            outgoing.push((route, self.key.probe(&self.id, Probe { kind: Kind::Ping, role: self.role, transaction: self.transactions })));
        }
        while self.sent.front().is_some_and(|sent| now.duration_since(sent.at) > DEAD_AFTER) { self.sent.pop_front(); }
        self.probe_at = now + match direct {
            Some(alive) if alive.samples >= QUICK_SAMPLES => KEEPALIVE,
            Some(_) => PUNCH_INTERVAL,
            // A path that just lost its route punches again at full speed.
            None if age < PUNCH_TIME || self.direct.is_some_and(|lost| now.duration_since(lost.heard) < DEAD_AFTER + PUNCH_TIME) => PUNCH_INTERVAL,
            None if self.bound || age < RETRY_SOON_TIME => KEEPALIVE,
            None => RETRY_LATER,
        };
        outgoing
    }

    /// The state to tell the server: when it changes, once the round trip is known well, and now and then.
    pub fn report(&mut self, now: Instant) -> Option<State> {
        let state = self.state(now);
        if state == State::Probing { return None; }
        let measured = self.direct.is_some_and(|alive| alive.samples >= QUICK_SAMPLES);
        if self.reported.is_some_and(|(reported, at, was_measured)|
            reported == state && was_measured == measured && now.duration_since(at) < REPORT_INTERVAL) { return None; }
        self.reported = Some((state, now, measured));
        Some(state)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: [u8; 32] = [9; 32];

    fn address(text: &str) -> SocketAddr { text.parse().unwrap() }

    /// Two ends whose probes arrive after `trip / 2` when `passes` lets them through.
    struct Pair {
        now: Instant,
        host: Path,
        member: Path,
        flying: Vec<(Instant, bool, Route, Vec<u8>)>,
        trip: Duration,
    }

    const HOST: &str = "203.0.113.1:1000";
    const MEMBER: &str = "198.51.100.2:2000";

    impl Pair {
        fn new() -> Self {
            let now = Instant::now();
            Self { now, host: Path::new([1; 8], &KEY, Role::Host, vec![address(MEMBER)], 5, now),
                member: Path::new([1; 8], &KEY, Role::Member, vec![address("10.0.0.9:1"), address(HOST)], 6, now),
                flying: Vec::new(), trip: Duration::from_millis(40) }
        }

        fn run(&mut self, time: Duration, passes: impl Fn(bool, Route) -> bool) {
            let end = self.now + time;
            while self.now < end {
                self.now += Duration::from_millis(10);
                for to_host in [false, true] {
                    let path = if to_host { &mut self.member } else { &mut self.host };
                    for (route, frame) in path.on_tick(self.now) {
                        if frame[0] == super::super::frames::BIND { path.on_bound(self.now); }
                        else if passes(to_host, route) { self.flying.push((self.now + self.trip / 2, to_host, route, frame)); }
                    }
                }
                let due: Vec<_> = self.flying.extract_if(.., |(at, ..)| *at <= self.now).collect();
                for (_, to_host, route, frame) in due {
                    let from = match route { Route::Relay => Route::Relay, Route::Direct(_) => Route::Direct(address(if to_host { MEMBER } else { HOST })) };
                    let path = if to_host { &mut self.host } else { &mut self.member };
                    if let Some(pong) = path.on_probe(from, &frame, self.now) && passes(!to_host, from) {
                        self.flying.push((self.now + self.trip / 2, !to_host, from, pong));
                    }
                }
            }
        }
    }

    fn reaches(route: Route) -> bool {
        route == Route::Direct(address(HOST)) || route == Route::Direct(address(MEMBER))
    }

    #[test]
    fn both_ends_connect_directly_and_measure_the_round_trip() {
        let mut pair = Pair::new();
        pair.run(Duration::from_millis(600), |_, route| reaches(route));
        for path in [&pair.host, &pair.member] {
            assert_eq!(path.state(pair.now), State::Direct);
            let trip = path.trip(pair.now).unwrap().as_millis();
            assert!((40..=50).contains(&trip), "{trip} ms");
        }
        assert_eq!(pair.member.route(pair.now), Some(Route::Direct(address(HOST))));
        assert_eq!(pair.member.report(pair.now), Some(State::Direct));
        assert_eq!(pair.member.report(pair.now), None, "told once");
        assert!(pair.member.accepts(Route::Direct(address(HOST))));
        assert!(!pair.member.accepts(Route::Direct(address("192.0.2.1:7"))));
        // An idle path costs one probe a second.
        pair.run(Duration::from_secs(2), |_, route| reaches(route));
        let mut probes = 0;
        for _ in 0..300 { pair.now += Duration::from_millis(10); probes += pair.member.on_tick(pair.now).len(); }
        assert!(probes <= 4 + 3 * 10, "{probes}");
    }

    #[test]
    fn a_member_behind_an_unpredictable_router_is_found_by_its_own_probe() {
        let mut pair = Pair::new();
        // The server told the host a port the member's router does not use towards it.
        pair.host.addresses = vec![address("198.51.100.2:4444")];
        pair.run(Duration::from_secs(1), |_, route| reaches(route));
        assert_eq!(pair.host.state(pair.now), State::Direct);
        assert_eq!(pair.host.route(pair.now), Some(Route::Direct(address(MEMBER))));
        assert_eq!(pair.member.state(pair.now), State::Direct);
    }

    #[test]
    fn the_relay_takes_over_before_the_game_gives_up_and_hands_back() {
        let mut pair = Pair::new();
        pair.run(Duration::from_secs(5), |_, _| false);
        assert_eq!(pair.member.state(pair.now), State::Lost);
        assert_eq!(pair.member.route(pair.now), None);
        for path in [&mut pair.host, &mut pair.member] { path.allow_relay(pair.now); }
        pair.run(Duration::from_millis(300), |_, route| route == Route::Relay);
        assert_eq!(pair.member.state(pair.now), State::Relay);
        assert_eq!(pair.member.route(pair.now), Some(Route::Relay));
        assert_eq!(pair.member.report(pair.now), Some(State::Relay));

        // A direct route that appears later is preferred; when it dies the relay is back within three seconds.
        pair.run(Duration::from_secs(6), |_, _| true);
        assert_eq!(pair.member.route(pair.now), Some(Route::Direct(address(HOST))));
        pair.run(Duration::from_millis(2900), |_, route| route == Route::Relay);
        assert_eq!(pair.member.route(pair.now), Some(Route::Relay));
        assert_eq!(pair.host.route(pair.now), Some(Route::Relay));
    }

    #[test]
    fn strangers_and_echoes_are_ignored() {
        let now = Instant::now();
        let mut path = Path::new([1; 8], &KEY, Role::Host, vec![address(MEMBER)], 5, now);
        let mut other = Path::new([1; 8], &[8; 32], Role::Member, vec![address(HOST)], 6, now);
        let frame = other.on_tick(now).remove(0).1;
        assert_eq!(path.on_probe(Route::Direct(address("192.0.2.1:7")), &frame, now), None);
        assert!(!path.accepts(Route::Direct(address("192.0.2.1:7"))));
        // Its own ping reflected back at it.
        let own = path.on_tick(now).remove(0).1;
        assert_eq!(path.on_probe(Route::Direct(address(MEMBER)), &own, now), None);
        assert_eq!(path.state(now), State::Probing);
    }
}
