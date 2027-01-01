//! Bomb! in a running match: the detonator, the terminals and what the bots do with them.
use super::*;
use super::super::bomb::{Bomb, Change, RoundEnd, Soldier};
use super::super::bots::{Objective, Task};
use super::super::match_info::BombNotice;
use super::super::score_feedback::{Kind, ObjectiveBonus};

/// A bot leaves a lying detonator to the players of its team for this long.
const PLAYERS_FIRST: Duration = Duration::from_secs(12);
/// How near its terminal a bot stands to work on it.
const BOT_REACH: f32 = 1.3;
/// How far from a terminal's middle a bot stands to work on it: clear of its body, corners included.
const STAND_OFF: f32 = 1.4;
/// How far above a terminal's base a bot looks while it works on it.
const WORK_HEIGHT: f32 = 1.2;
/// `ultimate_settings.juice` GameMode017 "Survival" charges Ultras this often.
const SURVIVAL_INTERVAL: Duration = Duration::from_secs(15);

/// What the instance remembers of a Bomb! round beside its rules.
pub(super) struct Play {
    pub bomb: Bomb,
    /// Since when the detonator lies where it is.
    lying_since: Option<Instant>,
    /// The terminal the attacking bots chose this round.
    target: usize,
    /// Teams (Alpha, Bravo) whose last soldier was announced.
    last_alive: [bool; 2],
    next_survival: Option<Instant>,
    /// Where bots stand at each terminal, once the navigation mesh is there.
    stands: Option<[[f32; 3]; 2]>,
}

impl Play {
    pub fn new(plan: &super::super::match_world::Plan) -> Option<Self> {
        let mut bomb = Bomb::new(plan.loading.bomb.as_ref()?, plan.rules.bomb.as_ref()?,
            super::super::match_world::first_attacker(plan.rules));
        bomb.lay_pickups(0, random_index);
        Some(Self { bomb, lying_since: None, target: 0, last_alive: [false; 2], next_survival: None, stands: None })
    }
}

impl Instance {
    /// Prepares the terminals for a round in which `attacker` attacks.
    pub(super) fn start_bomb_round(&mut self, attacker: team::Team) {
        let round = self.match_flow.as_ref().map_or(0, |flow| flow.round()) as usize;
        let Some(play) = &mut self.bomb else { return };
        let old = play.bomb.clear_pickups();
        play.bomb.lay_pickups(round, random_index);
        self.send_bomb("detonator-removed", |bomb, member| {
            let mut frames = bomb.hide_detonator(member.build, &member.ids);
            frames.extend(Bomb::hide_pickups(member.build, &old, &member.ids));
            frames.extend(bomb.clear_blast(member.build, &member.ids));
            frames
        });
        let play = self.bomb.as_mut().expect("a Bomb! match");
        play.bomb.start_round(attacker);
        play.last_alive = [false; 2];
        play.lying_since = None;
        self.send_bomb("bomb-round", |bomb, member| {
            let mut frames = super::super::zone_control::roles(member.build, bomb.attacker());
            frames.extend(bomb.gates(member.build, &member.ids));
            frames.extend(bomb.show_pickups(member.build, &mut member.ids));
            frames.extend(bomb.sites(member.build, &member.ids));
            frames.extend(bomb.tracked(member.build, &member.ids, |conn| agent_in_view(member, conn)));
            frames
        });
    }

    /// Play starts: the detonator lies in the attackers' spawn and the sites are active.
    pub(super) fn open_bomb_sites(&mut self, now: Instant) {
        let choice = random_index(2);
        let Some(play) = &mut self.bomb else { return };
        play.bomb.open();
        play.target = choice;
        play.lying_since = Some(now);
        play.next_survival = Some(now + SURVIVAL_INTERVAL);
        self.send_bomb("bomb-open", |bomb, member| {
            let mut frames = bomb.show_detonator(member.build, &mut member.ids);
            frames.extend(bomb.gates(member.build, &member.ids));
            frames.extend(bomb.sites(member.build, &member.ids));
            frames
        });
    }

    /// Everything about the mode a soldier who enters the match needs.
    pub(super) fn bomb_for_newcomer(play: &Play, member: &mut Member) -> Vec<u8> {
        let mut frames = super::super::zone_control::roles(member.build, play.bomb.attacker());
        frames.extend(play.bomb.show(member.build, &mut member.ids));
        let view: &Member = member;
        frames.extend(play.bomb.tracked(view.build, &view.ids, |conn| agent_in_view(view, conn)));
        frames
    }

    /// Sends each player what `frames` makes of the mode's state.
    fn send_bomb(&mut self, label: &'static str, frames: impl Fn(&Bomb, &mut Member) -> Vec<u8>) {
        let Some(play) = &self.bomb else { return };
        for seat in &mut self.members {
            let member = &mut seat.member;
            if !member.ready || member.brain.is_some() { continue; }
            let frames = frames(&play.bomb, member);
            if !frames.is_empty() { seat.send((label, frames), &self.log); }
        }
    }

    pub(super) fn send_bomb_carrier(&mut self) {
        self.send_bomb("bomb-carrier", |bomb, member| bomb.tracked(member.build, &member.ids, |conn| agent_in_view(member, conn)));
    }

    fn notify_bomb(&mut self, notice: impl Fn(&Member) -> Option<BombNotice>) {
        for seat in &self.members {
            let member = &seat.member;
            if !member.ready || member.brain.is_some() { continue; }
            let Some(notice) = notice(member) else { continue };
            seat.send(("bomb-notification", super::super::match_info::bomb_notification(member.build, &member.ids, notice)), &self.log);
        }
    }

    /// Whether a soldier can walk to `feet`: a detonator dropped anywhere else would be out of the match.
    fn bomb_ground(&self) -> impl Fn([f32; 3]) -> bool + 'static {
        let navigation = self.members.first().and_then(|seat| {
            let plan = seat.member.match_plan()?;
            super::super::navigation::for_map(seat.member.build, plan.map)
        });
        move |feet| navigation.is_none_or(|navigation| navigation.snap(feet).is_some_and(|at| distance(at, feet) <= 1.2))
    }

    /// The round's detonator, interactions and end conditions this tick.
    pub(super) fn play_bomb(&mut self, now: Instant) {
        let open = self.match_flow.as_ref().is_some_and(|flow| flow.round_open());
        if self.bomb.is_none() || !open { return; }
        let soldiers = self.living_soldiers();
        self.work_bots(now, &soldiers);
        let ground = self.bomb_ground();
        let play = self.bomb.as_mut().expect("a Bomb! match");
        let changes = play.bomb.tick(now, &soldiers, ground);
        self.bomb_changed(now, changes);
        self.collect_ultra_pickups(now, &soldiers);
        self.announce_last_alive(&soldiers);
        let play = self.bomb.as_mut().expect("a Bomb! match");
        let survived = play.next_survival.is_some_and(|at| now >= at);
        if survived { play.next_survival = Some(now + SURVIVAL_INTERVAL); }
        let (winner, charge) = (play.bomb.expiry_winner(), play.bomb.rules().survival_charge);
        self.match_flow.as_mut().expect("a match world").set_expiry_winner(winner);
        if survived && charge > 0 { for (conn, _, _) in soldiers { self.charge_objective(conn, charge); } }
        self.bomb_goals(now);
    }

    fn collect_ultra_pickups(&mut self, now: Instant, soldiers: &[Soldier]) {
        let play = self.bomb.as_mut().expect("a Bomb! match");
        let taken = play.bomb.take_pickups(now, soldiers);
        if taken.is_empty() { return; }
        let charge = play.bomb.rules().ultra_pickups.as_ref().map_or(0, |rules| rules.charge);
        let props: Vec<Id> = taken.iter().map(|&(prop, _)| prop).collect();
        self.send_bomb("ultra-pickup-removed", |_, member| Bomb::hide_pickups(member.build, &props, &member.ids));
        for (_, conn) in taken {
            self.log.event("ultra-pickup", json!({"instance": self.id, "conn": conn}));
            self.charge_objective(conn, charge);
        }
    }

    /// Defuse: dying charges the victim's Ultra (`scr_pvp_gm_020` "Enable Death Listener to Award Ultra Charge").
    pub(super) fn charge_victim(&mut self, conn: usize) {
        let charge = self.bomb.as_ref().map_or(0, |play| play.bomb.rules().death_charge);
        if charge > 0 { self.charge_objective(conn, charge); }
    }

    fn bomb_changed(&mut self, now: Instant, changes: Vec<Change>) {
        for change in changes {
            self.log.event("bomb", json!({"instance": self.id, "change": format!("{change:?}"),
                "round": self.match_flow.as_ref().map(|flow| flow.round())}));
            let attacking = self.bomb.as_ref().is_some_and(|play| play.bomb.armed().is_none());
            let terminal = Bomb::terminal_prop;
            match change {
                Change::HoldStarted { conn, site } => self.show_hold(conn, site, !attacking, true),
                Change::HoldAbandoned { conn, site } => self.show_hold(conn, site, !attacking, false),
                Change::Defused { conn, site } => self.show_hold(conn, site, true, false),
                Change::Planted { conn, site } => self.show_hold(conn, site, false, false),
                Change::Collected { .. } | Change::Dropped { .. } => {}
            }
            match change {
                Change::Collected { conn } => {
                    self.bomb.as_mut().expect("a Bomb! match").lying_since = None;
                    self.send_bomb("detonator-removed", |bomb, member| bomb.hide_detonator(member.build, &member.ids));
                    self.send_bomb_carrier();
                    self.send_bomb("bomb-sites", |bomb, member| bomb.sites(member.build, &member.ids));
                    self.notify_bomb(|member| agent_in_view(member, conn).map(BombNotice::Collected));
                }
                Change::Dropped { conn, .. } => {
                    self.bomb.as_mut().expect("a Bomb! match").lying_since = Some(now);
                    self.send_bomb("detonator", |bomb, member| bomb.show_detonator(member.build, &mut member.ids));
                    self.send_bomb_carrier();
                    self.send_bomb("bomb-sites", |bomb, member| bomb.sites(member.build, &member.ids));
                    self.notify_bomb(|member| Some(BombNotice::Dropped(agent_in_view(member, conn).unwrap_or(Id::NULL))));
                }
                Change::HoldStarted { conn, site } => self.notify_bomb(|member| agent_in_view(member, conn)
                    .map(|agent| BombNotice::HoldStarted { agent, terminal: terminal(site), attack: attacking })),
                Change::HoldAbandoned { conn, site } => self.notify_bomb(|member| agent_in_view(member, conn)
                    .map(|agent| BombNotice::HoldAbandoned { agent, terminal: terminal(site), attack: attacking })),
                Change::Planted { conn, site } => {
                    let fuse = self.bomb.as_ref().expect("a Bomb! match").bomb.fuse();
                    let snapshot = self.match_flow.as_mut().expect("a match world").start_fuse(now, fuse);
                    for seat in &mut self.members {
                        if !seat.member.ready { continue; }
                        let frames = seat.member.match_state(&snapshot);
                        seat.send(frames, &self.log);
                    }
                    self.send_bomb_carrier();
                    self.send_bomb("bomb-sites", |bomb, member| {
                        let mut frames = bomb.sites(member.build, &member.ids);
                        frames.extend(bomb.place_blast(member.build, &mut member.ids));
                        frames
                    });
                    self.notify_bomb(|member| Some(BombNotice::Planted { agent: agent_in_view(member, conn).unwrap_or(Id::NULL), terminal: terminal(site) }));
                    self.reward_bomb(conn, Kind::BombPlanted);
                }
                Change::Defused { conn, site } => {
                    let play = self.bomb.as_mut().expect("a Bomb! match");
                    let defender = play.bomb.attacker().opponent();
                    play.bomb.finish(None);
                    self.match_flow.as_mut().expect("a match world").knock_out(Some(defender));
                    self.send_bomb("bomb-sites", |bomb, member| bomb.sites(member.build, &member.ids));
                    self.notify_bomb(|member| Some(BombNotice::Defused { agent: agent_in_view(member, conn).unwrap_or(Id::NULL), terminal: terminal(site) }));
                    self.reward_bomb(conn, Kind::BombDefused);
                }
            }
        }
    }

    /// Shows the others that `conn` starts or stops working on a terminal; its own client plays that by itself.
    fn show_hold(&mut self, conn: usize, site: usize, defusing: bool, working: bool) {
        self.send_bomb("bomb-hold", |_, member| {
            if member.conn() == conn { return Vec::new(); }
            agent_in_view(member, conn).map_or_else(Vec::new, |agent| Bomb::interaction(member.build, agent, site, defusing, working, &member.ids))
        });
    }

    fn reward_bomb(&mut self, conn: usize, kind: Kind) {
        let charge = self.bomb.as_ref().map_or(0, |play| play.bomb.rules().objective_charge);
        self.credit_objective(conn, kind, LOCAL_PLAYER);
        self.charge_objective(conn, charge);
        self.sync_match_roster(false);
    }

    fn charge_objective(&mut self, conn: usize, charge: i32) {
        let Some(seat) = self.members.iter_mut().find(|seat| seat.member.conn() == conn) else { return };
        let member = &mut seat.member;
        let Some(gameplay) = member.gameplay.as_mut() else { return };
        let frames = gameplay.player.abilities.add_charge(member.build, &gameplay.player.inventory,
            super::super::abilities::ChargeEvent::Objective(charge), &member.ids);
        if !frames.is_empty() { seat.send(("objective-charge", frames), &self.log); }
    }

    fn announce_last_alive(&mut self, soldiers: &[Soldier]) {
        for side in [team::Team::Alpha, team::Team::Bravo] {
            let mut standing = soldiers.iter().filter(|&&(_, team, _)| team == side);
            let (Some(&(last, _, _)), None) = (standing.next(), standing.next()) else { continue };
            let members = self.members.iter().filter(|seat| seat.member.team == Some(side)).count();
            let Some(play) = &mut self.bomb else { return };
            if members < 2 || std::mem::replace(&mut play.last_alive[side as usize], true) { continue; }
            self.notify_bomb(|member| agent_in_view(member, last).map(BombNotice::LastAlive));
        }
    }

    /// `conn` died, left or was moved by an ability at `feet`.
    pub(super) fn lose_detonator(&mut self, conn: usize, feet: [f32; 3]) {
        if self.bomb.is_none() || !self.match_flow.as_ref().is_some_and(|flow| flow.round_open()) { return; }
        let ground = self.bomb_ground();
        let changes = self.bomb.as_mut().expect("a Bomb! match").bomb.lose(conn, feet, ground);
        self.bomb_changed(crate::game::time::now(), changes);
    }

    /// The winner of the running round by knockout; none while it goes on. `standing` counts living soldiers.
    pub(super) fn bomb_knockout(&mut self, standing: [usize; 2]) -> Option<team::Team> {
        let bomb = &mut self.bomb.as_mut()?.bomb;
        let (winner, end) = bomb.knockout(standing)?;
        bomb.finish(Some(end));
        Some(winner)
    }

    /// The round's play ended: tells everyone how, and blows up an armed terminal whose fuse burned down.
    pub(super) fn end_bomb_round(&mut self) {
        let round = self.match_flow.as_ref().map_or(0, |flow| flow.round());
        let Some(play) = &mut self.bomb else { return };
        let held = play.bomb.hold().map(|hold| (hold.conn, hold.site, play.bomb.armed().is_some()));
        let end = play.bomb.finish(None);
        let attackers = play.bomb.attacker();
        let pickups = play.bomb.clear_pickups();
        self.log.event("bomb-round-end", json!({"instance": self.id, "round": round, "end": format!("{end:?}"), "attackers": attackers}));
        if let Some((conn, site, defusing)) = held { self.show_hold(conn, site, defusing, false); }
        self.send_bomb("bomb-round-end", |bomb, member| {
            let mut frames = bomb.sites(member.build, &member.ids);
            frames.extend(Bomb::hide_pickups(member.build, &pickups, &member.ids));
            frames.extend(bomb.tracked(member.build, &member.ids, |conn| agent_in_view(member, conn)));
            frames.extend(bomb.explosion(member.build, round, &mut member.ids));
            frames
        });
        self.notify_bomb(|_| Some(BombNotice::RoundEnd(end)));
        if let Some(roam) = &mut self.roam { roam.get().set_tasks(Vec::new()); }
        if end == RoundEnd::Exploded { self.sync_match_roster(false); }
    }

    /// A client reports that its player starts or stops working on a terminal.
    pub(super) fn bomb_interaction(&mut self, index: usize, body: &[u8]) {
        let Ok((prop, working)) = Bomb::read_interaction(body) else { return };
        let member = &self.members[index].member;
        let conn = member.conn();
        let Some(soldier) = self.living_soldiers().into_iter().find(|&(other, _, _)| other == conn) else { return };
        let now = crate::game::time::now();
        if !self.match_flow.as_ref().is_some_and(|flow| flow.round_open()) { return; }
        let Some(play) = &mut self.bomb else { return };
        if play.bomb.work_pickup(now, soldier, prop, working) {
            self.log.event("ultra-pickup-hold", json!({"instance": self.id, "conn": conn, "working": working}));
            return;
        }
        let Some(site) = play.bomb.site_of(prop) else { return };
        let change = if !working { play.bomb.abandon(conn) }
            else if play.bomb.workable(soldier) == Some(site) { play.bomb.begin(now, soldier) } else { None };
        self.bomb_changed(now, change.into_iter().collect());
    }

    /// A kill's bonus in Bomb!: the detonator's carrier, or a kill within `near_kill_radius` of a terminal.
    pub(super) fn bomb_kill_bonus(&self, victim: usize, team: team::Team, killer: [f32; 3], fallen: [f32; 3]) -> Option<ObjectiveBonus> {
        let bomb = &self.bomb.as_ref()?.bomb;
        if bomb.carrier() == Some(victim) { return Some(ObjectiveBonus::BombCarrier); }
        let radius = bomb.rules().near_kill_radius;
        let near = (0..2).any(|site| distance(killer, bomb.terminal(site)) <= radius || distance(fallen, bomb.terminal(site)) <= radius);
        near.then_some(if team == bomb.attacker() { ObjectiveBonus::Offensive } else { ObjectiveBonus::Defensive })
    }

    pub(super) fn bomb_kill_charge(&self) -> i32 {
        self.bomb.as_ref().map_or(0, |play| play.bomb.rules().near_kill_charge)
    }

    /// A bot at its terminal holds the interaction as a player would, and lets go when it sees an enemy close by.
    fn work_bots(&mut self, now: Instant, soldiers: &[Soldier]) {
        let mut changes = Vec::new();
        for &soldier in soldiers {
            let (conn, _, feet) = soldier;
            let Some(brain) = self.members.iter().find(|seat| seat.member.conn() == conn).and_then(|seat| seat.member.brain.as_ref()) else { continue };
            let threatened = brain.threatened();
            let play = self.bomb.as_mut().expect("a Bomb! match");
            let Some(site) = play.bomb.workable(soldier) else { continue };
            let placed = play.stands.is_some_and(|stands| distance(stands[site], feet) <= BOT_REACH);
            if play.bomb.hold().is_some_and(|hold| hold.conn == conn) {
                if threatened { changes.extend(play.bomb.abandon(conn)); }
            } else if placed && !threatened {
                changes.extend(play.bomb.begin(now, soldier));
            }
        }
        self.bomb_changed(now, changes);
    }

    /// Sends the bots where the round needs them: one fetches a lying detonator, its carrier goes to plant, and one
    /// defender goes to defuse; the others fight over the terminals.
    fn bomb_goals(&mut self, now: Instant) {
        if self.roam.is_none() { return; }
        let soldiers = self.living_soldiers();
        let bots: std::collections::HashSet<usize> = self.members.iter().filter(|seat| seat.member.brain.is_some())
            .map(|seat| seat.member.conn()).collect();
        let navigation = self.members.first().and_then(|seat| {
            let plan = seat.member.match_plan()?;
            super::super::navigation::for_map(seat.member.build, plan.map)
        });
        let play = self.bomb.as_mut().expect("a Bomb! match");
        if play.stands.is_none() && let Some(navigation) = navigation {
            play.stands = Some([0, 1].map(|site| stand_at(navigation, play.bomb.detonator_home(), play.bomb.terminal(site))));
        }
        let (bomb, attacker) = (&play.bomb, play.bomb.attacker());
        let stand = |site: usize| play.stands.map_or_else(|| bomb.terminal(site), |stands| stands[site]);
        let nearest = |side: team::Team, spot: [f32; 3]| soldiers.iter().filter(|&&(conn, team, _)| team == side && bots.contains(&conn))
            .min_by(|a, b| distance(a.2, spot).total_cmp(&distance(b.2, spot))).map(|&(conn, _, _)| conn);
        let mut tasks = Vec::new();
        let holding = bomb.hold();
        let at_work = |conn: usize| holding.filter(|hold| hold.conn == conn).map(|hold| {
            let [x, y, z] = bomb.terminal(hold.site);
            [x, y + WORK_HEIGHT, z]
        });
        let objectives = if let Some(site) = bomb.armed() {
            let left = self.match_flow.as_ref().map_or(0, |flow| flow.seconds_left(now));
            let worker = holding.map(|hold| hold.conn).or_else(|| nearest(attacker.opponent(), stand(site)));
            if let Some(conn) = worker.filter(|conn| bots.contains(conn))
                && (holding.is_some() || u64::from(left) * 1000 >= bomb.rules().defuse_ms) {
                tasks.push((conn, Task { spot: stand(site), work: at_work(conn) }));
            }
            vec![Objective { spot: bomb.terminal(site), held_by: Some(attacker), captor: None, contested: false }]
        } else {
            if let Some(at) = bomb.lying() {
                let players = soldiers.iter().any(|&(conn, team, _)| team == attacker && !bots.contains(&conn));
                let waited = play.lying_since.is_none_or(|since| now.saturating_duration_since(since) >= PLAYERS_FIRST);
                if (!players || waited) && let Some(conn) = nearest(attacker, at) { tasks.push((conn, Task { spot: at, work: None })); }
            }
            if let Some(conn) = bomb.carrier().filter(|conn| bots.contains(conn)) {
                tasks.push((conn, Task { spot: stand(play.target), work: at_work(conn) }));
            }
            (0..2).map(|site| Objective { spot: bomb.terminal(site), held_by: Some(attacker.opponent()), captor: None, contested: false }).collect()
        };
        let roam = self.roam.as_mut().expect("bots roam their match").get();
        roam.set_objectives(objectives);
        roam.set_tasks(tasks);
    }
}

/// Where a bot stands to work on the terminal at `at`: beside it, where a walk from `from` arrives. The walkable
/// ground around a terminal can hold slivers that nothing leads to (Liberty Island's site B).
fn stand_at(navigation: &super::super::navigation::Navigation, from: [f32; 3], at: [f32; 3]) -> [f32; 3] {
    let beside: Vec<[f32; 3]> = (0..12).filter_map(|step| {
        let angle = std::f32::consts::TAU * step as f32 / 12.;
        navigation.snap([at[0] + STAND_OFF * angle.sin(), at[1], at[2] + STAND_OFF * angle.cos()])
    }).collect();
    let closest = |spots: &mut dyn Iterator<Item = [f32; 3]>| {
        let off = |spot: &[f32; 3]| (distance([spot[0], at[1], spot[2]], at) - STAND_OFF).abs();
        spots.filter(|spot| (spot[1] - at[1]).abs() <= 1.).min_by(|a, b| off(a).total_cmp(&off(b))).map(|spot| (off(&spot), spot))
    };
    // Without a plain way (one that needs a jump), the spot itself has to do.
    closest(&mut beside.iter().filter_map(|&spot| navigation.route(from, spot).last().copied())).filter(|&(off, _)| off <= 1.)
        .or_else(|| closest(&mut beside.iter().copied())).map_or(at, |(_, spot)| spot)
}
