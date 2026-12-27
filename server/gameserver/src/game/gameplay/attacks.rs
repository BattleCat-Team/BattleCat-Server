//! What a modified client can send, and that the server stops it. Ignored tests are open gaps.
use super::*;
use super::super::actions::{AmmoOperation, WeaponAction};

const FIRE: i32 = 5;
const RELOAD: i32 = 4;

/// A living player with an M4A1 on open ground.
struct Attacker {
    game: Gameplay,
    ids: IdTable,
    action: WeaponAction,
    weapon: &'static crate::build::WeaponCombat,
}

impl Attacker {
    fn new() -> Self {
        let build = crate::build::season3();
        let body = crate::wire::Message::parse(&fixture!("season3-m4a1-shot-input")).unwrap().body;
        let mut action = input::decode(build, &body, LOCAL_PLAYER, None).unwrap().weapon_actions.remove(0);
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER]);
        ids.add(&match_info::practice_ids());
        let mut game = Gameplay::default();
        game.player.phase = Phase::Playing;
        game.on_loadout(build, Id::from_guid("EC556D615F737E2800030008DA78AECE").unwrap().into(), &mut ids).unwrap().unwrap();
        game.player.health = 100.;
        // The recorded shot's view direction.
        game.player.position.angle = 0.9476;
        let held = game.player.inventory.held_weapon().unwrap();
        (action.item, action.item_type, action.reload_state) = (held.item, held.item_type, 0);
        Self { game, ids, weapon: &build.combat.weapons[&action.item_type], action }
    }

    fn ammo(&self) -> content::Ammo { self.game.player.inventory.weapon(self.action.item).unwrap().0 }

    /// Milliseconds between two rounds at the weapon's own cadence.
    fn interval(&self) -> f32 {
        let (_, bonus) = self.game.player.inventory.weapon(self.action.item).unwrap();
        60_000. / (self.weapon.rpm.max(self.weapon.burst_rpm) * (1. + bonus.rpm.max(0.)))
    }

    /// Sends one ammunition report at `now`, stamped `clock` by the client; the rounds the server accepts.
    fn send(&mut self, kind: i32, clip: i32, reserve: Option<i32>, now: u64, clock: i64) -> i32 {
        self.action.echo.sequence += 1;
        self.action.ammo_operations = Some(vec![AmmoOperation { kind, counter: 0, clip: Some(clip), reserve }]);
        let moment = Moment { server_clock: now, clock: now, raw_clock: clock, held: 0, acted_at: [0.; 3] };
        self.game.on_weapon_action(crate::build::season3(), &self.action, &mut self.ids, moment);
        self.game.take_shots().iter().map(|shot| shot.rounds).sum()
    }
}

#[test]
#[ignore = "only flagged: rounds come out of the reserve once the clip is empty"]
fn a_client_that_never_reloads_stops_at_an_empty_clip() {
    let mut attacker = Attacker::new();
    let (clip, interval) = (attacker.ammo().clip, attacker.interval());
    let fired: i32 = (0..100).map(|round| {
        let now = 10_000 + (round as f32 * interval) as u64;
        attacker.send(FIRE, clip - 1, None, now, now as i64)
    }).sum();
    assert!(fired <= clip + 1, "{fired} rounds from a clip of {clip} without a reload");
}

#[test]
#[ignore = "only flagged: the server does not enforce reload times"]
fn a_reload_takes_its_time() {
    let mut attacker = Attacker::new();
    let (start, interval) = (attacker.ammo(), attacker.interval());
    let mut now = 10_000.;
    for round in 1..=start.clip {
        now += interval;
        assert_eq!(attacker.send(FIRE, start.clip - round, None, now as u64, now as i64), 1);
    }
    attacker.send(RELOAD, start.clip, Some(start.reserve - start.clip), now as u64 + 1, now as i64 + 1);
    now += interval;
    let fired = attacker.send(FIRE, start.clip - 1, None, now as u64, now as i64);
    assert_eq!(fired, 0, "fired {interval} ms after emptying the clip; a reload takes {:?} ms", attacker.weapon.empty_reload_ms);
}

#[test]
#[ignore = "only flagged, as a changed clock: the cadence is measured on the client's clock"]
fn a_slowed_client_clock_does_not_hide_rapid_fire() {
    let mut attacker = Attacker::new();
    let (start, interval) = (attacker.ammo().clip, attacker.interval());
    let fired: i32 = (0..25).map(|round| {
        let now = 10_000 + (round as f32 * interval / 1.13) as u64;
        attacker.send(FIRE, start - 1 - round, None, now, 10_000 + (round as f32 * interval) as i64)
    }).sum();
    assert_eq!(fired, 25, "the shot budget tolerates it");
    let summary = attacker.game.conduct.summary();
    let cadence = &summary["cadence"][attacker.action.item_type.to_guid()];
    let ratio = cadence["rounds"].as_f64().unwrap() / cadence["expected"].as_f64().unwrap();
    assert!(ratio > 1.08, "the log shows {ratio:.2} times the cadence");
}

#[test]
fn reloads_that_take_no_time_are_flagged() {
    let mut attacker = Attacker::new();
    let interval = attacker.interval();
    let (mut now, clip) = (10_000., attacker.ammo().clip);
    for _ in 0..5 {
        for round in 1..=clip {
            now += interval;
            attacker.send(FIRE, clip - round, None, now as u64, now as i64);
        }
        let reserve = attacker.ammo().reserve;
        attacker.send(RELOAD, clip, Some(reserve - clip), now as u64 + 1, now as i64 + 1);
    }
    let flags = attacker.game.conduct.flags();
    assert_eq!(flags.iter().map(|flag| flag.kind).collect::<Vec<_>>(), ["fast-reload"], "{flags:?}");
}

#[test]
#[ignore = "open gap: an implausible position is applied"]
fn a_teleport_leaves_the_player_where_they_were() {
    let mut attacker = Attacker::new();
    let game = &mut attacker.game;
    let mut at = game.player.position.position;
    let origin = game.player.origin;
    let mut report = |game: &mut Gameplay, sequence: i32, to: [f32; 3], now: u64| {
        let mut batch = input::Batch::default();
        batch.positions.push((sequence, std::array::from_fn(|axis| to[axis] - origin[axis])));
        let checkpoint = input::Checkpoint { sequence, clock: now as i64 };
        game.on_movement(crate::build::season3(), &batch, checkpoint, &mut attacker.ids, now);
        game.player.input = Some(checkpoint);
    };
    report(game, 1, at, 10_000);
    at = game.player.position.position;
    report(game, 2, [at[0] + 100., at[1], at[2]], 10_033);
    assert_eq!(game.implausible_moves, 1, "the check notices it");
    assert_eq!(game.player.position.position, at);
}
