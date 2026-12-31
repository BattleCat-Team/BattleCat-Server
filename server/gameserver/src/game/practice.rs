//! Practice host settings; shared player execution lives in gameplay.rs.
use std::time::Duration;

/// When a loadout, faction, ability or character chosen during play takes effect
/// (server.ini [Practice] LoadoutChange).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum LoadoutChange {
    #[default]
    Immediate,
    /// At the next respawn, as the client announces ("Changes apply on respawn").
    Respawn,
}

/// The unreleased zombie horde (server.ini [Practice] ZombieHorde): off, unlocked by the Rabbid hunt as the original
/// scripts intended, or with its buttons working at once (the scripts' `zombieEasterEggSkipButtons`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ZombieHorde {
    Off,
    #[default]
    RabbidHunt,
    Ready,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Settings {
    pub session: Duration,
    pub loadout_change: LoadoutChange,
    /// Players who share one Practice world (server.ini [Practice] PlayersPerWorld).
    pub players_per_world: usize,
    pub zombie_horde: ZombieHorde,
    /// Bots stand in the closed "Abilities & Ultras" area (server.ini [Practice] AbilityBots).
    pub ability_bots: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self { session: Duration::from_secs(60 * 60), loadout_change: LoadoutChange::Immediate, players_per_world: 1,
            zombie_horde: ZombieHorde::default(), ability_bots: true }
    }
}
