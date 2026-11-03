//! Server limits on what a client reports about its own shots and movement.

use crate::build::{CombatBonus, WeaponCombat};

/// The weapon cadence a client may exceed, for timing and rounding.
const RATE_TOLERANCE: f32 = 1.15;
/// Rounds that may arrive together after batching or network jitter.
const BURST_ROUNDS: f32 = 3.;
/// Horizontal speed no movement exceeds for long (server policy, above sprinting and sliding).
const MAX_SPEED: f32 = 10.;
/// Horizontal distance that may arrive together; a longer jump is a teleport.
const MAX_STRIDE: f32 = 10.;
/// After implausible movement, the player's shots count again after this time.
pub const SUSPECT_MS: u64 = 2000;

/// Rounds a player can fire: the budget refills at the weapon's cadence (its burst cadence for burst
/// weapons) and holds a few rounds.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ShotBudget {
    rounds: f32,
    at: u64,
}

impl ShotBudget {
    /// Takes `rounds` fired at `now`; false when the weapon cannot fire that fast.
    pub fn take(&mut self, weapon: &WeaponCombat, bonus: CombatBonus, rounds: i32, now: u64) -> bool {
        let per_minute = weapon.rpm.max(weapon.burst_rpm) * (1. + bonus.rpm.max(0.)) * RATE_TOLERANCE;
        let elapsed = now.saturating_sub(self.at) as f32 / 60_000.;
        self.rounds = (self.rounds + elapsed * per_minute).min(BURST_ROUNDS);
        self.at = now;
        let rounds = rounds as f32;
        if rounds > self.rounds { return false; }
        self.rounds -= rounds;
        true
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Movement {
    Plausible,
    /// Reported before the client applied the server's placement; neither applied nor counted.
    Stale,
    Implausible,
}

/// Horizontal distance a player can cover: refills at `MAX_SPEED` and holds `MAX_STRIDE`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MovementBudget {
    metres: f32,
    at: u64,
    placed: bool,
}

impl Default for MovementBudget {
    fn default() -> Self {
        Self { metres: MAX_STRIDE, at: 0, placed: false }
    }
}

impl MovementBudget {
    /// The server placed the player. Records already in flight still carry the old position, so
    /// positions farther than a stride from the placement are stale until one arrives near it.
    pub fn place(&mut self) {
        self.placed = true;
    }

    /// Spends the horizontal distance between two reported positions at `now`.
    pub fn spend(&mut self, from: [f32; 3], to: [f32; 3], now: u64) -> Movement {
        let distance = (to[0] - from[0]).hypot(to[2] - from[2]);
        if self.placed {
            if distance > MAX_STRIDE { return Movement::Stale; }
            self.placed = false;
        }
        let elapsed = now.saturating_sub(self.at) as f32 / 1000.;
        self.metres = (self.metres + elapsed * MAX_SPEED).min(MAX_STRIDE);
        self.at = now;
        if distance > self.metres {
            self.metres = 0.;
            return Movement::Implausible;
        }
        self.metres -= distance;
        Movement::Plausible
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn weapon(rpm: f32, burst_rpm: f32) -> WeaponCombat {
        WeaponCombat { damage: [10.; 3], ranges: [10., 20., 30.], multipliers: [1.; 13], bullets_per_round: 1, rpm, burst_rpm }
    }

    #[test]
    fn rounds_follow_the_weapon_cadence_with_a_small_burst() {
        let rifle = weapon(600., 0.);
        let mut budget = ShotBudget::default();
        // A full budget takes three rounds at once, then one round per cadence interval (100 ms).
        assert!((0..3).all(|_| budget.take(&rifle, CombatBonus::default(), 1, 10_000)));
        assert!(!budget.take(&rifle, CombatBonus::default(), 1, 10_000));
        assert!(budget.take(&rifle, CombatBonus::default(), 1, 10_100));
        assert!(!budget.take(&rifle, CombatBonus::default(), 1, 10_150));
        // Sustained fire at twice the cadence fails.
        let mut budget = ShotBudget::default();
        let fired = (0..100).filter(|shot| budget.take(&rifle, CombatBonus::default(), 1, 20_000 + shot * 50)).count();
        assert!((55..=62).contains(&fired), "{fired}");
        // A burst weapon fires at its burst cadence; attachment bonuses raise the cadence.
        let burst = weapon(275., 1000.);
        let mut budget = ShotBudget::default();
        assert!((0..30).all(|shot| budget.take(&burst, CombatBonus::default(), 1, 30_000 + shot * 60)));
        let fast = CombatBonus { rpm: 0.5, ..CombatBonus::default() };
        let mut budget = ShotBudget::default();
        assert!((0..30).all(|shot| budget.take(&rifle, fast, 1, 40_000 + shot * 70)));
    }

    #[test]
    fn movement_beyond_running_speed_or_a_teleport_is_implausible() {
        let mut budget = MovementBudget::default();
        let mut at = [0.; 3];
        // Sprinting at 8 m/s for ten seconds, reported every 50 ms.
        for step in 1..=200 {
            let next = [at[0] + 0.4, at[1], at[2]];
            assert_eq!(budget.spend(at, next, step * 50), Movement::Plausible, "step {step}");
            at = next;
        }
        // Falling does not count; a 30 m jump does.
        assert_eq!(budget.spend(at, [at[0], at[1] - 40., at[2]], 10_100), Movement::Plausible);
        assert_eq!(budget.spend(at, [at[0] + 30., at[1], at[2]], 10_150), Movement::Implausible);
        // Moving at 15 m/s exhausts the budget within seconds.
        let mut budget = MovementBudget::default();
        let flagged = (1..=60).any(|step| budget.spend([0.; 3], [0.75, 0., 0.], step * 50) == Movement::Implausible);
        assert!(flagged);
    }

    #[test]
    fn positions_reported_before_a_far_server_placement_are_stale() {
        let mut budget = MovementBudget::default();
        let spawn = [100., 0., 0.];
        budget.place();
        // Records in flight still name the death position; the first one at the spawn settles it.
        assert_eq!(budget.spend(spawn, [0.; 3], 1000), Movement::Stale);
        assert_eq!(budget.spend(spawn, [0.5, 0., 0.], 1010), Movement::Stale);
        assert_eq!(budget.spend(spawn, [100.2, 0., 0.], 1020), Movement::Plausible);
        assert_eq!(budget.spend([100.2, 0., 0.], [130., 0., 0.], 1070), Movement::Implausible);
    }
}
