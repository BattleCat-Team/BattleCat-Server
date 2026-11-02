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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Settings {
    pub session: Duration,
    pub loadout_change: LoadoutChange,
    /// Players who share one Practice world (server.ini [Practice] PlayersPerWorld).
    pub players_per_world: usize,
}

impl Default for Settings {
    fn default() -> Self {
        Self { session: Duration::from_secs(60 * 60), loadout_change: LoadoutChange::Immediate, players_per_world: 1 }
    }
}
