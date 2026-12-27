//! Live scoreboards of the running matches, from the game server and the extension VPS workers.
use std::cmp::Reverse;
use std::collections::HashMap;

use eframe::egui::{self, Color32, RichText};
use serde::Deserialize;
use serde_json::Value;

const FLAGGED: Color32 = Color32::from_rgb(240, 190, 90);

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Board {
    #[serde(rename = "match")]
    pub id: String,
    pub state: String,
    pub seconds_left: u32,
    pub scores: [i32; 2],
    pub players: Vec<Player>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Player {
    pub profile: String,
    pub name: String,
    pub bot: bool,
    pub team: Option<String>,
    pub kills: i32,
    /// Kills of people, not bots.
    pub player_kills: i32,
    pub deaths: i32,
    pub assists: i32,
    pub headshot_kills: i32,
    pub damage: i32,
    pub score: i32,
    pub ping: u32,
    /// Shots, hits and moves the game server's checks refused.
    pub refused: u64,
    /// What the anti-cheat noticed; older servers send none.
    #[serde(default)]
    pub flags: Vec<Flag>,
}

#[derive(Deserialize)]
pub struct Flag { pub text: String }

impl Player {
    fn ratio(&self) -> f32 { self.kills as f32 / self.deaths.max(1) as f32 }

    fn headshots(&self) -> f32 { 100. * self.headshot_kills as f32 / self.kills.max(1) as f32 }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Column { Kills, PlayerKills, Deaths, Assists, Ratio, Headshots, Damage, Score, Ping, Refused, Flags }

const COLUMNS: [(Column, &str, &str); 11] = [
    (Column::Flags, "Flags", "What the anti-cheat noticed. A reason to watch the player, not proof."),
    (Column::Kills, "Kills", "All kills, bots included."),
    (Column::PlayerKills, "vs players", "Kills of people, not bots."),
    (Column::Deaths, "Deaths", ""),
    (Column::Assists, "Assists", ""),
    (Column::Ratio, "K/D", "Kills per death."),
    (Column::Headshots, "Headshots", "Share of the kills that were headshots."),
    (Column::Damage, "Damage", ""),
    (Column::Score, "Score", ""),
    (Column::Ping, "Ping", ""),
    (Column::Refused, "Refused", "Shots, hits and moves the server's checks refused. A few are normal on a bad connection."),
];

/// What the host wants to do with a player of a scoreboard.
pub struct Pick {
    pub profile: String,
    pub ban: bool,
}

pub fn parse(value: Value) -> Result<Vec<Board>, String> {
    serde_json::from_value(value).map_err(|error| error.to_string())
}

/// A table of players, best first by `sort`; clicking a column's title sorts by it.
pub fn table<'a>(ui: &mut egui::Ui, id: impl std::hash::Hash + std::fmt::Debug, players: impl Iterator<Item = &'a Player>, sort: &mut Column,
    discord: &HashMap<String, String>) -> Option<Pick> {
    let mut players: Vec<&Player> = players.collect();
    players.sort_by_key(|player| Reverse(match sort {
        Column::Kills => player.kills as i64,
        Column::PlayerKills => player.player_kills as i64,
        Column::Deaths => player.deaths as i64,
        Column::Assists => player.assists as i64,
        Column::Ratio => (player.ratio() * 1000.) as i64,
        Column::Headshots => (player.headshots() * 1000.) as i64,
        Column::Damage => player.damage as i64,
        Column::Score => player.score as i64,
        Column::Ping => player.ping as i64,
        Column::Refused => player.refused as i64,
        Column::Flags => player.flags.len() as i64,
    }));
    let mut pick = None;
    egui::Grid::new(id).striped(true).num_columns(COLUMNS.len() + 2).spacing([12.0, 6.0]).show(ui, |ui| {
        ui.scope(|ui| {
            // Lines up the tables of both teams.
            ui.set_min_width(110.0);
            ui.label(RichText::new("Player").strong());
        });
        ui.label("");
        for (column, title, help) in COLUMNS {
            let title = ui.selectable_label(*sort == column, title);
            let title = if help.is_empty() { title } else { title.on_hover_text(help) };
            if title.clicked() { *sort = column; }
        }
        ui.end_row();
        for player in players {
            if player.bot {
                ui.weak(&player.name);
            } else if ui.link(&player.name).on_hover_text("Open this player's page").clicked() {
                pick = Some(Pick { profile: player.profile.clone(), ban: false });
            }
            ui.horizontal(|ui| {
                if player.bot { return; }
                if let Some(discord) = discord.get(&player.profile)
                    && ui.small_button("Copy Discord ID").on_hover_text(discord).clicked() {
                    ui.ctx().copy_text(discord.clone());
                }
                if ui.small_button(RichText::new("Ban...").color(Color32::from_rgb(230, 90, 90))).on_hover_text("Asks before banning.").clicked() {
                    pick = Some(Pick { profile: player.profile.clone(), ban: true });
                }
            });
            for (column, ..) in COLUMNS {
                let text = match column {
                    Column::Kills => player.kills.to_string(),
                    Column::PlayerKills => player.player_kills.to_string(),
                    Column::Deaths => player.deaths.to_string(),
                    Column::Assists => player.assists.to_string(),
                    Column::Ratio => format!("{:.2}", player.ratio()),
                    Column::Headshots => format!("{:.0} %", player.headshots()),
                    Column::Damage => player.damage.to_string(),
                    Column::Score => player.score.to_string(),
                    Column::Ping => player.ping.to_string(),
                    Column::Refused => player.refused.to_string(),
                    Column::Flags => if player.flags.is_empty() { "-".to_owned() } else { player.flags.len().to_string() },
                };
                if player.bot { ui.weak(text); }
                else if column == Column::Flags && !player.flags.is_empty() {
                    let reasons = player.flags.iter().map(|flag| format!("• {}", flag.text)).collect::<Vec<_>>().join("\n");
                    ui.colored_label(Color32::from_rgb(230, 90, 90), text).on_hover_text(reasons);
                }
                else if column == Column::Refused && player.refused > 0 { ui.colored_label(FLAGGED, text); }
                else { ui.label(text); }
            }
            ui.end_row();
        }
    });
    pick
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scoreboards_are_read_as_the_game_server_sends_them() {
        let boards = parse(serde_json::json!([{"match": "a", "build": "main_1963", "map": "arena", "mode": "tdm", "state": "InGame",
            "secondsLeft": 61, "scores": [3, 4], "players": [{"profile": "p", "name": "One", "bot": false, "team": "alpha", "kills": 6,
            "playerKills": 2, "deaths": 0, "assists": 1, "headshotKills": 3, "damage": 700, "score": 650, "ping": 30, "refused": 0}]}])).unwrap();
        assert_eq!((boards[0].id.as_str(), boards[0].scores), ("a", [3, 4]));
        assert_eq!((boards[0].players[0].ratio(), boards[0].players[0].headshots()), (6., 50.));
    }
}
