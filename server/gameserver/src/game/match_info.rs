//! Native match metadata and the PvP game-mode clock.

use std::time::Duration;

use crate::build::{Build, Codec, MatchMap, MatchMode};
use crate::wire::{Id, IdTable, Writer};

use super::playlists::{LocText, TeamLayout, PRACTICE_MAP, PRACTICE_MODE};
use super::team::Team;

/// Native PvPGameModeStates values this server uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GameModeState {
    Lobby = 1,
    WaitingForPlayers = 4,
    LoadoutSelection = 5,
    MapIntro = 6,
    PreGamePlayerPresentation = 7,
    FactionAndLoadoutSelection = 8,
    RoundStart = 9,
    PlayerPreparation = 10,
    InGame = 11,
    PostRoundLogic = 12,
    RoundEnd = 13,
    PostGamePreVictory = 14,
    PostGameVictory = 15,
    PostGamePlayerPresentation = 16,
    PostGameResults = 17,
    PostGameCleanUp = 18,
}

/// Native game-mode type ShootingRange, instead of the client's default unspecified mode.
const SHOOTING_RANGE: i32 = 27;

pub fn practice_ids() -> [Id; 2] {
    [PRACTICE_MAP, PRACTICE_MODE]
}

/// Native MatchInfo serializers: Season 3 266be00, Season 2 1b208b0.
pub fn practice(build: &Build, ids: &IdTable) -> Vec<u8> {
    definition(build, ids, Definition { mode: PRACTICE_MODE, mode_type: SHOOTING_RANGE, variant_type: 0, mode_name: LocText::EMPTY,
        map: PRACTICE_MAP, map_name: LocText::EMPTY, map_description: LocText::EMPTY, teams: &[], score_limit: 0, rounds: 1, rounds_to_win: 1, playlist: Id::NULL,
        icons: ["", ""] })
}

pub fn lobby_ids(mode: &MatchMode, map: Option<&MatchMap>) -> Vec<Id> {
    let mut ids = vec![mode.id, mode.label];
    if let Some(map) = map { ids.extend([map.id, map.label, map.description]); }
    ids
}

pub fn lobby(build: &Build, ids: &IdTable, mode: &MatchMode, map: Option<&MatchMap>, teams: &[TeamLayout<'_>]) -> Vec<u8> {
    match_definition(build, ids, mode, map, teams, 0, Id::NULL)
}

/// The IDs a match world's MatchInfo names.
pub fn match_ids(mode: &MatchMode, map: &MatchMap) -> Vec<Id> {
    let mut ids = lobby_ids(mode, Some(map));
    ids.push(mode.playlist);
    ids
}

/// `playlist` (event +624, game mode +1984) selects the team layout `OrganizedPvP:GetTeamLayout` reads.
pub(super) fn match_definition(build: &Build, ids: &IdTable, mode: &MatchMode, map: Option<&MatchMap>, teams: &[TeamLayout<'_>],
    score_limit: i32, playlist: Id) -> Vec<u8> {
    definition(build, ids, played(mode, map, teams, score_limit, playlist))
}

fn played<'a>(mode: &'a MatchMode, map: Option<&'a MatchMap>, teams: &'a [TeamLayout<'a>], score_limit: i32, playlist: Id) -> Definition<'a> {
    Definition { playlist,
        mode: mode.id, mode_type: mode.native_type, variant_type: mode.variant_type,
        mode_name: LocText { guid: mode.label, text: &mode.name, line_version: mode.label_version },
        map: map.map_or(Id::NULL, |m| m.id),
        map_name: map.map_or(LocText::EMPTY, |m| LocText { guid: m.label, text: &m.name, line_version: m.label_version }),
        map_description: map.map_or(LocText::EMPTY, |m| LocText { guid: m.description, text: "", line_version: m.description_version }),
        teams, score_limit, rounds: mode.rules.as_ref().map_or(1, |rules| rules.rounds),
        rounds_to_win: mode.rules.as_ref().map_or(1, |rules| rules.rounds_to_win),
        icons: [mode.icon_sprite.as_deref().unwrap_or(""), mode.large_icon_sprite.as_deref().unwrap_or("")],
    }
}

struct Definition<'a> {
    mode: Id,
    mode_type: i32,
    variant_type: i32,
    mode_name: LocText<'a>,
    map: Id,
    map_name: LocText<'a>,
    map_description: LocText<'a>,
    teams: &'a [TeamLayout<'a>],
    score_limit: i32,
    rounds: i32,
    rounds_to_win: i32,
    /// Sprite strings the MatchInfo handler (`1cd89b0`) loads into the HUD mode icons.
    icons: [&'a str; 2],
    playlist: Id,
}

fn definition(build: &Build, ids: &IdTable, info: Definition<'_>) -> Vec<u8> {
    let mut w = Writer::with_ids(ids);
    write_definition(&mut w, build.codec, &info, Id::NULL);
    w.id(info.playlist);
    w.into_message(build.events.match_info)
}

/// The common match definition (S3 266be00); MatchInfo adds the playlist after it.
fn write_definition(w: &mut Writer, codec: Codec, info: &Definition<'_>, match_id: Id) {
    let season3 = codec == Codec::Season3;
    w.id(info.mode);
    w.id(match_id);
    w.int(info.mode_type);
    w.int(info.variant_type);
    info.mode_name.write(w);
    LocText::EMPTY.write(w);
    w.empty();
    w.i64(0);
    w.i64(0);
    // Round settings (definition +248): the HUD shows Escort and Zone Control's score layout only with two rounds.
    w.boolean(false);
    w.int(info.rounds);
    w.int(info.rounds_to_win);
    w.id(info.map);
    info.map_name.write(w);
    info.map_description.write(w);
    w.empties(if season3 { 9 } else { 8 });
    w.int(0); // Default weather variant.
    w.int(0);
    w.boolean(false);
    w.i64(0);
    w.int(info.score_limit); // Native GetGameModeMaxScore reads this field.
    w.int(0);
    for icon in info.icons { w.string(icon); }
    w.int(1);
    w.boolean(false);
    w.uint(info.teams.len() as u32);
    for team in info.teams { team.write(w, codec); }
    w.boolean(false);
    w.boolean(false);
    if season3 {
        w.boolean(true);
    }
}

/// GameModeState: state, duration, remaining/played milliseconds (ZigZag), paused.
/// Zero duration disables the timer. Repeated states retain played time, so duration = played + remaining.
pub fn game_mode_state(build: &Build, state: GameModeState, duration: Duration, played: Duration) -> Vec<u8> {
    state_message(build, state, duration, duration.saturating_sub(played), played, false)
}

pub(super) fn match_clock(build: &Build, snapshot: &super::match_world::Snapshot) -> Vec<u8> {
    state_message(build, snapshot.state, snapshot.duration, snapshot.duration.saturating_sub(snapshot.elapsed), Duration::ZERO, snapshot.paused)
}

pub(super) fn game_mode_overtime(build: &Build, overtime: Option<super::match_world::OvertimeSnapshot>) -> Vec<u8> {
    let Some(opcode) = build.events.game_mode_overtime else { return Vec::new() };
    let mut w = Writer::default();
    w.float(overtime.map_or(-1., |meter| meter.progress));
    w.float(overtime.map_or(0., |meter| meter.depletion_rate));
    w.boolean(overtime.is_some());
    w.boolean(overtime.is_some_and(|meter| meter.paused));
    w.into_message(opcode)
}
fn state_message(build: &Build, state: GameModeState, duration: Duration, remaining: Duration, offset: Duration, paused: bool) -> Vec<u8> {
    let milliseconds = |time: Duration| i64::try_from(time.as_millis()).expect("state time");
    let mut w = Writer::default();
    w.int(state as i32);
    w.i64(milliseconds(duration));
    w.i64(milliseconds(remaining));
    w.i64(milliseconds(offset));
    w.boolean(paused);
    w.into_message(build.events.game_mode_state)
}

pub(super) fn round_info(build: &Build, completed: &[super::match_world::RoundResult], current: Option<Duration>) -> Vec<u8> {
    let Some(opcode) = build.events.game_mode_round else { return Vec::new() };
    let mut w = Writer::default();
    w.uint((completed.len() + usize::from(current.is_some())) as u32);
    let mut wins = [0; 12];
    for round in completed {
        write_round(&mut w, round.duration, round.elapsed, round.winner, round.scores);
        if let Some(winner) = round.winner { wins[winner as usize] += 1; }
    }
    if let Some(duration) = current { write_round(&mut w, duration, Duration::ZERO, None, [0; 2]); }
    for wins in wins { w.int(wins); }
    w.int(0);
    w.into_message(opcode)
}

fn write_round(w: &mut Writer<'_>, duration: Duration, elapsed: Duration, winner: Option<Team>, scores: [i32; 2]) {
    w.i64(duration.as_millis() as i64);
    w.i64(elapsed.as_millis() as i64);
    w.uint(u32::from(winner.is_some()));
    if let Some(winner) = winner { w.int(winner as i32); }
    w.uint(12);
    for slot in 0..12 { w.int(scores.get(slot).copied().unwrap_or(0)); }
}

/// The preset loadouts the selection offers in place of the default ones, and the factions. Each event replaces three
/// lists of the client's game mode rules: what is available, hidden and locked.
pub(super) fn round_rules(build: &Build, rules: &crate::build::RoundRules, attacks: bool, ids: &mut IdTable) -> Vec<u8> {
    let mut frames = Vec::new();
    if let Some(opcode) = build.events.loadout_rules {
        let offered = if rules.loadouts.is_empty() {
            crate::content::get().loadouts.iter().map(|loadout| loadout.id).collect()
        } else { rules.loadouts.clone() };
        frames.extend(super::events::announce(build, ids, &offered));
        let mut w = Writer::with_ids(ids);
        w.uint(offered.len() as u32);
        for &loadout in &offered { w.id(loadout); }
        w.uint(0);
        w.uint(0);
        frames.extend(w.into_message(opcode));
    }
    let factions = rules.factions_of(attacks);
    if let Some(opcode) = build.events.faction_rules.filter(|_| !factions.is_empty()) {
        let hidden: Vec<i32> = crate::content::get().factions.keys().copied().filter(|faction| !factions.contains(faction)).collect();
        let mut w = Writer::default();
        for list in [factions, &hidden, &[]] {
            w.uint(list.len() as u32);
            for &faction in list { w.int(faction); }
        }
        frames.extend(w.into_message(opcode));
    }
    frames
}

/// Lets each ability be chosen once in a team.
pub(super) fn unique_abilities(build: &Build, ids: &mut IdTable) -> Vec<u8> {
    let Some(opcode) = build.events.ability_limits else { return Vec::new() };
    let mut abilities: Vec<Id> = crate::content::get().factions.values().flat_map(|faction| faction.abilities.iter().copied()).collect();
    abilities.sort_by_key(|id| (id.high, id.low));
    let mut frames = super::events::announce(build, ids, &abilities);
    let mut w = Writer::with_ids(ids);
    w.uint(abilities.len() as u32);
    for &ability in &abilities { w.id(ability); w.int(1); }
    frames.extend(w.into_message(opcode));
    frames
}

pub(super) enum EliminationNotice {
    MatchDraw,
    RoundEnd,
    DrawCount(i32),
    Knockout(Id),
    TrophyWarning,
    TrophySpawn,
    /// The trophy's carrier won the round.
    RoundEndTrophy(Id),
    /// The match's last round ended by trophy.
    WinFromTrophy,
}

pub(super) fn elimination_notification(build: &Build, ids: &IdTable, notice: EliminationNotice) -> Vec<u8> {
    let Some(opcode) = build.events.game_mode_notification else { return Vec::new() };
    let (kind, agent, value) = match notice {
        EliminationNotice::MatchDraw => (36, Id::NULL, 0),
        EliminationNotice::RoundEnd => (38, Id::NULL, 0),
        EliminationNotice::DrawCount(draws) => (48, Id::NULL, draws),
        EliminationNotice::Knockout(agent) => (75, agent, 0),
        EliminationNotice::TrophyWarning => (60, Id::NULL, 0),
        EliminationNotice::TrophySpawn => (73, Id::NULL, 0),
        EliminationNotice::RoundEndTrophy(agent) => (76, agent, 0),
        EliminationNotice::WinFromTrophy => (37, Id::NULL, 0),
    };
    notification(opcode, ids, kind, agent, Id::NULL, value)
}

/// Escort checkpoint reached notifications (`pvpgamemodeeventnotifications.fruit`), as `scr_pvp_esc_checkpoint`
/// sends them:
/// - `Linear_CheckpointReached` (27): the payload as the agent (pin 110, the tracked entity converted to an agent) and
///   the checkpoint's 1-based index as the value (pin 120); no entity.
/// - `Escort_Checkpoint_*_Reached` (32, 33, 35) for the announcer (`isac_triggers.juice`): type only.
pub(super) fn escort_checkpoint_notification(build: &Build, ids: &IdTable, checkpoint: usize, delivered: bool) -> Vec<u8> {
    let Some(opcode) = build.events.game_mode_notification else { return Vec::new() };
    let mut frames = notification(opcode, ids, 27, super::escort::PAYLOAD, Id::NULL, checkpoint as i32 + 1);
    let voice = if delivered { 35 } else if checkpoint == 0 { 32 } else { 33 };
    frames.extend(notification(opcode, ids, voice, Id::NULL, Id::NULL, 0));
    frames
}

/// Zone Control's notifications, which the announcer voices (`isac_triggers.juice`), as `scr_pvp_ctrl2` sends them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ZoneNotice {
    /// A zone was captured and its phase goes on: the phase.
    ZoneTaken(i32),
    /// The next phase opened, or only the last zone is left: the phase.
    PhaseOpened(i32),
    /// The second attack starts, against a full clear or a partial score.
    SecondAttack { full_clear: bool },
    /// The second attack is within 5 % of the score to beat.
    NearScoreToBeat,
}

pub(super) fn zone_notification(build: &Build, ids: &IdTable, notice: ZoneNotice) -> Vec<u8> {
    let Some(opcode) = build.events.game_mode_notification else { return Vec::new() };
    let (kind, value) = match notice {
        ZoneNotice::ZoneTaken(phase) => (26, phase),
        ZoneNotice::PhaseOpened(phase) => (27, phase),
        ZoneNotice::SecondAttack { full_clear: true } => (29, 0),
        ZoneNotice::SecondAttack { full_clear: false } => (30, 0),
        ZoneNotice::NearScoreToBeat => (102, 0),
    };
    notification(opcode, ids, kind, Id::NULL, Id::NULL, value)
}

/// Event 471: a `GameModeEventNotificationType` (`pvpgamemodeeventnotifications.fruit`, ordinal), agent, entity and
/// value.
fn notification(opcode: u16, ids: &IdTable, kind: i32, agent: Id, entity: Id, value: i32) -> Vec<u8> {
    let mut w = Writer::with_ids(ids);
    w.int(kind);
    w.id(agent);
    w.id(entity);
    w.int(value);
    w.into_message(opcode)
}

/// Hot Shot's notifications (`TrophyHunter_*`), which its HUD lists and voices.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum HotShotNotice {
    /// A soldier dropped bounties: the soldier.
    BountyDropped(Id),
    /// The soldier became the Hot Shot.
    Assigned(Id),
    /// The Hot Shot died or left.
    Defeated(Id),
    /// The next soldier in line for the Hot Shot.
    OnDeck(Id),
    /// An enemy bounty collected, worth `value` points.
    Secured(Id, i32),
    /// An allied bounty denied.
    Denied(Id),
    /// The match runs on in streak overtime (`Linear_Overtime`).
    Overtime,
}

pub(super) fn hot_shot_notification(build: &Build, ids: &IdTable, notice: HotShotNotice) -> Vec<u8> {
    let Some(opcode) = build.events.game_mode_notification else { return Vec::new() };
    let (kind, agent, value) = match notice {
        HotShotNotice::BountyDropped(agent) => (0, agent, 0),
        HotShotNotice::Assigned(agent) => (1, agent, 0),
        HotShotNotice::Defeated(agent) => (2, agent, 0),
        HotShotNotice::OnDeck(agent) => (4, agent, 0),
        HotShotNotice::Secured(agent, value) => (5, agent, value),
        HotShotNotice::Denied(agent) => (6, agent, 0),
        HotShotNotice::Overtime => (28, Id::NULL, 0),
    };
    notification(opcode, ids, kind, agent, Id::NULL, value)
}

/// Bomb!'s notifications, which its HUD lists and voices; the script names the soldier and the terminal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum BombNotice {
    Collected(Id),
    Dropped(Id),
    /// A soldier starts or stops working on a terminal; `attack` for a plant, otherwise a defusal.
    HoldStarted { agent: Id, terminal: Id, attack: bool },
    HoldAbandoned { agent: Id, terminal: Id, attack: bool },
    Planted { agent: Id, terminal: Id },
    Defused { agent: Id, terminal: Id },
    /// The last soldier standing of a team.
    LastAlive(Id),
    RoundEnd(super::bomb::RoundEnd),
}

pub(super) fn bomb_notification(build: &Build, ids: &IdTable, notice: BombNotice) -> Vec<u8> {
    let Some(opcode) = build.events.game_mode_notification else { return Vec::new() };
    let (kind, agent, entity, value) = match notice {
        BombNotice::Collected(agent) => (96, agent, Id::NULL, 0),
        BombNotice::Dropped(agent) => (97, agent, Id::NULL, 0),
        BombNotice::HoldStarted { agent, terminal, attack } => (if attack { 100 } else { 87 }, agent, terminal, 0),
        BombNotice::HoldAbandoned { agent, terminal, attack } => (if attack { 99 } else { 89 }, agent, terminal, 0),
        BombNotice::Planted { agent, terminal } => (93, agent, terminal, 0),
        BombNotice::Defused { agent, terminal } => (92, agent, terminal, 0),
        BombNotice::LastAlive(agent) => (98, agent, Id::NULL, 0),
        BombNotice::RoundEnd(end) => (101, Id::NULL, Id::NULL, end as i32),
    };
    notification(opcode, ids, kind, agent, entity, value)
}

pub(super) fn durations(build: &Build, rules: &crate::build::MatchRules) -> Vec<u8> {
    let mut w = Writer::default();
    for value in rules.state_durations_ms { w.i64(value as i64); }
    w.into_message(build.events.game_mode_durations)
}

pub(super) fn initial_scores(build: &Build) -> Vec<u8> {
    team_scores(build, [0; 2])
}

/// The winning teams (S3 278, handler `1803fb0` → `1cd99b0` game mode +760), empty for a draw;
/// `OrganizedPvp:GetWinningTeam` shows the first. The three trailing bools are left unset.
pub(super) fn match_winners(build: &Build, winners: &[super::team::Team]) -> Vec<u8> {
    let Some(delimiter) = build.events.match_winners else { return Vec::new() };
    let mut w = Writer::default();
    w.uint(winners.len() as u32);
    for &team in winners { w.int(super::team::native(Some(team))); }
    // Trailing flags: S2 `1b20de0` reads two, S3 `266c340` three; both pack into one byte.
    for _ in 0..3 { w.boolean(false); }
    w.into_message(delimiter)
}

pub(super) struct ResultRow<'a> {
    /// The player's match-roster entity in the recipient's ID table.
    pub entity: Id,
    pub profile: &'a str,
    pub name: &'a str,
    pub team: super::team::Team,
    /// `BCShared:PlayerFactions` of the character the player last played (record +592, the scoreboard's faction icon).
    pub faction: i32,
    pub stats: super::match_roster::Stats,
    /// Player account level shown on the scoreboard and lineup (defaults to 1).
    pub level: i32,
    /// Player Prestige level shown on the scoreboard and lineup (0 when not prestiged).
    pub prestige_level: i32,
    /// Whether the player is on an active Prestige track (record +768, read by GetMatchResultAgentInfo).
    pub is_prestiging: bool,
    /// What the post-game lineup dresses and arms the player's display character with; none before a loadout.
    pub outfit: Option<Id>,
    pub weapon: Option<&'a crate::content::LoadoutWeapon>,
}

impl ResultRow<'_> {
    /// The UIDs a row names, which the recipient's ID table must hold.
    pub fn items(&self) -> impl Iterator<Item = Id> + '_ {
        self.outfit.into_iter().chain(self.weapon.into_iter().flat_map(|weapon| std::iter::once(weapon.item_type)
            .chain(weapon.modifiers.iter().copied()))).chain(HIGHLIGHT_RULES.iter().map(|rule| rule.name.guid))
    }
}

/// Ranks a highlight variant asks for (`BCShared:PvPMatchResultStatVariant`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Variant {
    OverallBest = 0,
    OverallSecond = 1,
    OverallThird = 2,
    TeamBest = 3,
    Fallback = 4,
}

/// One `PvPMatchResultHighlightInfo` of `pvpgamemodeconstantdata.juice`, for the statistics the server keeps: the
/// `RShared:PvPMatchResultHighlight` type, its name, the least value, whether lower values are better, and the
/// variants a player can earn with their display priority.
struct HighlightRule {
    kind: i32,
    name: LocText<'static>,
    value: fn(&super::match_roster::Stats) -> f32,
    threshold: Option<f32>,
    lower_is_better: bool,
    variants: &'static [(Variant, i32)],
}

const fn line(low: u64, high: u64, text: &'static str, line_version: u32) -> LocText<'static> {
    LocText { guid: Id { low, high }, text, line_version }
}

static HIGHLIGHT_RULES: [HighlightRule; 22] = [
    HighlightRule { kind: 1, name: line(0x77CAF2155FDA4FB9, 0x00021FCABFBEC4B5, "Damage", 3), value: |s| s.damage as f32,
        threshold: Some(1000.), lower_is_better: false, variants: &[(Variant::OverallBest, 515), (Variant::TeamBest, 415),
            (Variant::OverallSecond, 315), (Variant::OverallThird, 215), (Variant::Fallback, 115)] },
    HighlightRule { kind: 3, name: line(0x77CAF2155FDA4FDA, 0x0002FBA83C14B326, "Least Damage Taken", 7), value: |s| s.damage_received as f32,
        threshold: None, lower_is_better: true, variants: &[(Variant::OverallBest, 40)] },
    HighlightRule { kind: 4, name: line(0x77CAF2155FDA4FDA, 0x0002FBA83C14B326, "Most Damage Taken", 8), value: |s| s.damage_received as f32,
        threshold: Some(1000.), lower_is_better: false, variants: &[(Variant::OverallBest, 410)] },
    HighlightRule { kind: 7, name: line(0x77CAF2155FD3F57A, 0x000368E08FDF7737, "Fewest Deaths", 8), value: |s| s.deaths as f32,
        threshold: None, lower_is_better: true, variants: &[(Variant::OverallBest, 50)] },
    HighlightRule { kind: 8, name: line(0x77CAF2155FDA50C6, 0x00036B0F9A178D84, "Headshot Kills", 3), value: |s| s.headshot_kills as f32,
        threshold: Some(5.), lower_is_better: false, variants: &[(Variant::OverallBest, 520), (Variant::TeamBest, 420), (Variant::Fallback, 120)] },
    HighlightRule { kind: 13, name: line(0x77CAF2155FD3F55A, 0x000368DCDB3E7E04, "Kills", 7), value: |s| s.kills as f32,
        threshold: Some(5.), lower_is_better: false, variants: &[(Variant::OverallBest, 550), (Variant::TeamBest, 450),
            (Variant::OverallSecond, 350), (Variant::OverallThird, 250), (Variant::Fallback, 118)] },
    HighlightRule { kind: 28, name: line(0x77CAF2155FDA5083, 0x00036B034EE62B03, "Score", 3), value: |s| s.score as f32,
        threshold: Some(1000.), lower_is_better: false, variants: &[(Variant::TeamBest, 540)] },
    HighlightRule { kind: 30, name: line(0x77CAF2155FDA5069, 0x00036AFF845B24C8, "Assists", 4), value: |s| s.assists as f32,
        threshold: Some(10.), lower_is_better: false, variants: &[(Variant::OverallBest, 525), (Variant::TeamBest, 425)] },
    HighlightRule { kind: 40, name: line(0x77CAF2155FD3F495, 0x000368D03BAF2E12, "Kill/Death Ratio", 9),
        value: |s| s.kills as f32 / s.deaths.max(1) as f32, threshold: Some(1.), lower_is_better: false,
        variants: &[(Variant::OverallBest, 560), (Variant::TeamBest, 460), (Variant::Fallback, 160)] },
    HighlightRule { kind: 43, name: line(0x77CAF2155FD3F508, 0x000368D4DCBF808C, "Killstreak", 5), value: |s| s.longest_streak as f32,
        threshold: Some(4.), lower_is_better: false, variants: &[(Variant::OverallBest, 545), (Variant::TeamBest, 445)] },
    HighlightRule { kind: 31, name: line(0x02F480B96537D402, 0x0003CE8E349FE22E, "Savior Kills", 4), value: |s| s.savior_kills as f32,
        threshold: Some(5.), lower_is_better: false, variants: &[(Variant::OverallBest, 520)] },
    HighlightRule { kind: 36, name: line(0x77CAF2155FDA4FFC, 0x00036AF36C80EF7A, "Escorting Time", 4), value: |s| s.escorting as f32,
        threshold: Some(60.), lower_is_better: false, variants: &[(Variant::OverallBest, 580), (Variant::Fallback, 180)] },
    HighlightRule { kind: 9, name: line(0x77CAF2155FDA50B0, 0x00036B0B79763035, "Damage Healed", 4), value: |s| s.healing_done as f32,
        threshold: Some(100.), lower_is_better: false, variants: &[(Variant::OverallBest, 570), (Variant::TeamBest, 470),
            (Variant::OverallSecond, 370), (Variant::OverallThird, 270), (Variant::Fallback, 170)] },
    HighlightRule { kind: 17, name: line(0x02F480B9653BFCFD, 0x0002C1AD35BC2EB4, "Defensive Kills", 4), value: |s| s.defensive_kills as f32,
        threshold: Some(5.), lower_is_better: false, variants: &[(Variant::OverallBest, 520)] },
    HighlightRule { kind: 18, name: line(0x02F480B9653BFD58, 0x0002C1B1599BF068, "Offensive Kills", 3), value: |s| s.offensive_kills as f32,
        threshold: Some(5.), lower_is_better: false, variants: &[(Variant::OverallBest, 520)] },
    HighlightRule { kind: 27, name: line(0x77CAF2155FDA5095, 0x00036B07122796A8, "Zone Captures", 4), value: |s| s.captures as f32,
        threshold: Some(3.), lower_is_better: false, variants: &[(Variant::OverallBest, 580), (Variant::TeamBest, 480),
            (Variant::OverallSecond, 380), (Variant::OverallThird, 280)] },
    HighlightRule { kind: 29, name: line(0x02F480B9653BFAB7, 0x0002C199A001F409, "Objective Score", 3), value: |s| s.objective_score as f32,
        threshold: Some(1000.), lower_is_better: false, variants: &[(Variant::OverallBest, 580)] },
    HighlightRule { kind: 35, name: line(0x77CAF2155FDA5019, 0x00036AF78730E110, "Capturing Time", 3), value: |s| s.capturing_time as f32,
        threshold: Some(60.), lower_is_better: false, variants: &[(Variant::OverallBest, 580), (Variant::TeamBest, 480), (Variant::Fallback, 180)] },
    HighlightRule { kind: 37, name: line(0x02F480B9653BFB1C, 0x0002C19DE53A7095, "Contesting Time", 3), value: |s| s.contesting_time as f32,
        threshold: Some(30.), lower_is_better: false, variants: &[(Variant::OverallBest, 580), (Variant::Fallback, 180)] },
    HighlightRule { kind: 39, name: line(0x02F480B9654D07BB, 0x0002C1B7BF6C44E6, "Time as High Value Target", 4), value: |s| s.time_as_hvt as f32,
        threshold: Some(30.), lower_is_better: false, variants: &[(Variant::OverallBest, 580), (Variant::Fallback, 180)] },
    HighlightRule { kind: 45, name: line(0xBCDE37F1616D956D, 0x0002CF7F3EDB625F, "Bounties Collected", 5), value: |s| s.tokens_collected as f32,
        threshold: Some(10.), lower_is_better: false, variants: &[(Variant::OverallBest, 581), (Variant::Fallback, 180)] },
    HighlightRule { kind: 53, name: line(0xBCDE37F161815064, 0x0002CDD78A2D980F, "Most Bounty Denials", 4), value: |s| s.token_denials as f32,
        threshold: Some(5.), lower_is_better: false, variants: &[(Variant::OverallBest, 580)] },
];

/// `Participated` (type 116, priority 0): every player who earned nothing else.
const PARTICIPATED: i32 = 116;

/// One player's lineup highlight.
#[derive(Debug, Clone, Copy)]
struct Highlight {
    kind: i32,
    variant: Variant,
    value: f32,
    name: LocText<'static>,
}

/// Each player's highlight as the original rules pick it: among the variants the player earns, the one with the
/// highest priority; `Participated` otherwise. `OverallBest` and `TeamBest` for a given stat are awarded to at
/// most one player (broken by `rows`' ranked order) so tied players do not duplicate 1st-place highlights.
fn highlights(rows: &[&ResultRow<'_>]) -> Vec<Highlight> {
    let mut claimed_overall = std::collections::HashSet::new();
    let mut claimed_team = std::collections::HashSet::new();
    rows.iter().map(|row| {
        let picked = HIGHLIGHT_RULES.iter().flat_map(|rule| {
            let value = (rule.value)(&row.stats);
            let better = |other: &&&ResultRow<'_>| {
                let theirs = (rule.value)(&other.stats);
                if rule.lower_is_better { theirs < value } else { theirs > value }
            };
            let qualifies = if rule.lower_is_better { true } else { value > 0. && rule.threshold.is_none_or(|least| value >= least) };
            let ahead = rows.iter().filter(better).count();
            let team_ahead = rows.iter().filter(|other| other.team == row.team).filter(better).count();
            let overall_free = !claimed_overall.contains(&rule.kind);
            let team_free = !claimed_team.contains(&(rule.kind, row.team as usize));
            rule.variants.iter().filter(move |&&(variant, _)| qualifies && match variant {
                Variant::OverallBest => ahead == 0 && overall_free,
                Variant::OverallSecond => ahead == 1 || (ahead == 0 && !overall_free),
                Variant::OverallThird => ahead == 2,
                Variant::TeamBest => team_ahead == 0 && team_free,
                Variant::Fallback => true,
            }).map(move |&(variant, priority)| (priority, Highlight { kind: rule.kind, variant, value, name: rule.name }))
        }).max_by_key(|&(priority, _)| priority).map(|(_, highlight)| highlight)
            .unwrap_or(Highlight { kind: PARTICIPATED, variant: Variant::Fallback, value: 0., name: LocText::EMPTY });
        match picked.variant {
            Variant::OverallBest => { claimed_overall.insert(picked.kind); }
            Variant::TeamBest => { claimed_team.insert((picked.kind, row.team as usize)); }
            _ => {}
        }
        picked
    }).collect()
}

/// What a match result shows to one recipient.
pub(super) struct Results<'a> {
    pub match_id: Id,
    pub mode: &'a MatchMode,
    pub map: &'a MatchMap,
    pub teams: &'a [TeamLayout<'a>],
    pub score_limit: i32,
    pub scores: [i32; 2],
    pub winners: &'a [super::team::Team],
    pub local: Option<super::team::Team>,
    pub xp_before: i32,
    pub xp_after: i32,
    pub level_before: i32,
    pub level_after: i32,
    pub rows: &'a [ResultRow<'a>],
}

/// Native PvPMatchResultStat indexes (enum string at S3 46dfde0) of the statistics the server keeps.
const DAMAGE_DONE: usize = 0;
const DAMAGE_RECEIVED: usize = 2;
const DEATHS: usize = 5;
const HEADSHOTS_DONE: usize = 6;
const HEALING_DONE: usize = 7;
const KILLS: usize = 11;
const DEFENSIVE_KILLS: usize = 15;
const OFFENSIVE_KILLS: usize = 16;
const CAPTURE_POINTS_CAPTURED: usize = 25;
const PVP_SCORE: usize = 26;
const GENERAL_ASSISTS: usize = 28;
const SAVIOR_KILLS: usize = 29;
const CAPTURING_TIME: usize = 37;
const ESCORTING_TIME: usize = 38;
const CONTESTING_TIME: usize = 39;
const TROPHY_PICKED_UP: usize = 41;
const LINEAR_CONTROL_CAPTURING_TIME: usize = 42;
const SURVIVE_DURATION: usize = 44;
const GAME_MODE_OBJECTIVES: usize = 58;
const RESULT_STATS: usize = 59;

/// Players best first by match score, with combat stats breaking ties.
pub(super) fn rank(stats: &super::match_roster::Stats) -> impl Ord + use<> {
    (std::cmp::Reverse(stats.score), std::cmp::Reverse(stats.kills), std::cmp::Reverse(stats.damage), stats.deaths)
}

/// The match result the post-game screens list (S3 285, retained by `115a570`; S2 281). The top-level personal bests
/// and XP booster contributions stay zero. Teams list their players best first, and the MVP team is the
/// team whose first player is the best (`264e9e0` takes that team's first player).
pub(super) fn match_results(build: &Build, ids: &IdTable, results: &Results<'_>) -> Vec<u8> {
    use super::team::native;
    let Some(delimiter) = build.events.match_results else { return Vec::new() };
    let mut ranked = results.rows.iter().collect::<Vec<_>>();
    ranked.sort_by_key(|row| rank(&row.stats));
    let highlights = highlights(&ranked);
    // The post-game MVP scene shows the best player even without kills; its name and card come from this team.
    let mvp = ranked.first().map(|row| row.team);
    let local = results.local.map_or(0, |team| results.scores[team as usize]);
    let other = results.local.map_or(0, |team| results.scores[team.opponent() as usize]);
    let mut w = Writer::with_ids(ids);
    for _ in 0..8 { w.int(0); } // Best score and XP overall and per category.
    w.uint(0); // Best XP per award.
    w.uint(1); // One result.
    for value in [results.level_before, results.xp_before, results.level_after, results.xp_after, 0, 0, local, other] {
        w.int(value);
    } // Levels and XP before and after, then the scores.
    for _ in 0..3 {
        for _ in 0..4 { w.int(0); }
        w.uint(0);
    }
    w.int(native(results.winners.first().copied()));
    w.int(native(mvp));
    w.int(native(results.local));
    for slot in 0..12 {
        let members = ranked.iter().filter(|row| row.team as usize == slot).collect::<Vec<_>>();
        w.uint(members.len() as u32);
        for row in members {
            let highlight = highlights[ranked.iter().position(|other| std::ptr::eq(*other, *row)).expect("a ranked row")];
            write_result_row(&mut w, build, row, highlight);
        }
        w.int(results.scores.get(slot).copied().unwrap_or(0));
        w.int(-1);
    }
    for _ in 0..3 { w.boolean(false); }
    write_definition(&mut w, build.codec, &played(results.mode, Some(results.map), results.teams, results.score_limit, Id::NULL),
        results.match_id);
    w.uint(0);
    for _ in 0..build.layout.result_trailer_ints { w.int(0); }
    for _ in 0..build.layout.result_trailer_lists { w.uint(0); }
    w.boolean(false);
    w.into_message(delimiter)
}

fn write_result_row(w: &mut Writer, build: &Build, row: &ResultRow<'_>, highlight: Highlight) {
    w.id(row.entity);
    w.byte(2); // Native account identity represented as text.
    w.string(row.profile);
    // A literal text's line is -1 (S3 literal setter 676bb0); this reader takes it unsigned.
    LocText { guid: super::match_roster::LITERAL_NAME, text: row.name, line_version: u32::MAX }.write(w);
    LocText::EMPTY.write(w);
    w.int(row.faction);
    w.id(Id::NULL);
    w.id(row.outfit.unwrap_or(Id::NULL)); // Record +616, the lineup's player outfit (`19dc000` pin 40).
    // Record +640/+644/+700/+648, the lineup highlight (`194e430`): type, variant, value and name.
    w.int(highlight.kind);
    w.int(highlight.variant as i32);
    w.float(highlight.value);
    highlight.name.write(w);
    // Record +720/+736: attachments and weapon item UIDs (`19cb470`), which the lineup resolves as item types.
    let modifiers = row.weapon.map_or(&[][..], |weapon| &weapon.modifiers);
    w.uint(modifiers.len() as u32);
    for &modifier in modifiers { w.id(modifier); }
    w.id(row.weapon.map_or(Id::NULL, |weapon| weapon.item_type));
    w.uint(0);
    w.uint(0);
    w.id(Id::NULL);
    let mut stats = [0.; RESULT_STATS];
    for (index, value) in [
        (DAMAGE_DONE, row.stats.damage),
        (DAMAGE_RECEIVED, row.stats.damage_received),
        (DEATHS, row.stats.deaths),
        (HEADSHOTS_DONE, row.stats.headshot_kills),
        (HEALING_DONE, row.stats.healing_done),
        (KILLS, row.stats.kills),
        (DEFENSIVE_KILLS, row.stats.defensive_kills),
        (OFFENSIVE_KILLS, row.stats.offensive_kills),
        (CAPTURE_POINTS_CAPTURED, row.stats.captures),
        (PVP_SCORE, row.stats.score),
        (GENERAL_ASSISTS, row.stats.assists),
        (SAVIOR_KILLS, row.stats.savior_kills),
        (CAPTURING_TIME, row.stats.capturing_time),
        (ESCORTING_TIME, row.stats.escorting),
        (CONTESTING_TIME, row.stats.contesting_time),
        (TROPHY_PICKED_UP, row.stats.tokens_collected),
        (LINEAR_CONTROL_CAPTURING_TIME, row.stats.linear_capturing_time),
        (SURVIVE_DURATION, row.stats.survive_duration),
        (GAME_MODE_OBJECTIVES, row.stats.objective_score),
    ] {
        stats[index] = value as f32;
    }
    for value in stats { w.float(value); }
    w.int(row.level.max(1)); // Level (record +372, XPTypes::BattleCatXP = 8 -> offset 0)
    for index in 0..build.layout.result_row_ints {
        // index 2 is XPTypes::PrestigeXP = 11 (record +384, read by GetMatchResultAgentLevel).
        let value = if index == 2 && row.prestige_level > 0 { row.prestige_level } else { -1 };
        w.int(value);
    }
    w.boolean(row.is_prestiging);
}

/// Assets store rows; Snowdrop serializes the four matrix columns, including translation last.
pub(super) fn player_presentation_transforms(build: &Build, transforms: &[[[f32; 4]; 4]]) -> Vec<u8> {
    let mut w = Writer::default();
    w.uint(transforms.len() as u32);
    for matrix in transforms {
        for column in 0..4 {
            for row in matrix { w.float(row[column]); }
        }
    }
    w.into_message(build.events.player_presentation_transforms)
}

/// One score per native team slot; Alpha and Bravo are slots 0 and 1.
pub(super) fn team_scores(build: &Build, scores: [i32; 2]) -> Vec<u8> {
    let mut w = Writer::default();
    for slot in 0..12 { w.int(scores.get(slot).copied().unwrap_or(0)); }
    w.into_message(build.events.team_scores)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::{all, season2, season3};
    use crate::game::world::LOCAL_PLAYER;
    use crate::wire::{Message, hex};

    #[test]
    fn winner_circle_uses_the_maps_stage_in_native_column_order() {
        for build in [season2(), season3()] {
            let map = build.matchmaking.maps.iter().find(|m| m.key == "arena").unwrap();
            let stages = &map.loading.as_ref().unwrap().player_presentation_transforms;
            let message = Message::parse(&player_presentation_transforms(build, stages)).unwrap();
            assert_eq!(message.opcode, build.events.player_presentation_transforms);
            assert_eq!(message.body, fixture!("player-presentation-transforms"));
            // A second authored location must survive independently, rather than reusing Arena's preset.
            let other = [[1., 0., 0., 123.], [0., 1., 0., 45.], [0., 0., 1., -67.], [0., 0., 0., 1.]];
            let message = Message::parse(&player_presentation_transforms(build, &[stages[0], other])).unwrap();
            assert_eq!(message.body[0], 2);
            let translation: Vec<_> = message.body[113..129].chunks_exact(4)
                .map(|v| f32::from_le_bytes(v.try_into().unwrap())).collect();
            assert_eq!(translation, [123., 45., -67., 1.]);
        }
    }

    #[test]
    fn highlights_follow_the_original_thresholds_and_priorities() {
        use crate::game::match_roster::Stats;
        use crate::game::team::Team;
        let row = |team, stats| ResultRow { entity: LOCAL_PLAYER, profile: "", name: "", team, faction: 0, stats, level: 1, prestige_level: 0, is_prestiging: false, outfit: None, weapon: None };
        let rows = [row(Team::Alpha, Stats { kills: 9, deaths: 2, longest_streak: 6, ..Stats::default() }),
            row(Team::Alpha, Stats { kills: 6, deaths: 6, damage: 1500, ..Stats::default() }),
            row(Team::Bravo, Stats { kills: 2, deaths: 7, ..Stats::default() })];
        let picked = highlights(&rows.iter().collect::<Vec<_>>()).iter().map(|highlight| (highlight.kind, highlight.variant)).collect::<Vec<_>>();
        // Kill/Death Ratio's best (560) beats Kills (550) and Killstreak (545); damage over its threshold is the
        // second player's best (515 beats Kills second 350); the third took no damage, as everyone (Least Damage Taken).
        assert_eq!(picked, [(40, Variant::OverallBest), (1, Variant::OverallBest), (3, Variant::OverallBest)]);
    }

    #[test]
    fn tied_players_do_not_duplicate_overall_best_highlight() {
        use crate::game::match_roster::Stats;
        use crate::game::team::Team;
        let row = |team, stats| ResultRow { entity: LOCAL_PLAYER, profile: "", name: "", team, faction: 0, stats, level: 1, prestige_level: 0, is_prestiging: false, outfit: None, weapon: None };
        let rows = [
            row(Team::Alpha, Stats { kills: 12, deaths: 12, score: 1500, ..Stats::default() }),
            row(Team::Alpha, Stats { kills: 12, deaths: 12, score: 1400, ..Stats::default() }),
        ];
        let picked: Vec<_> = highlights(&rows.iter().collect::<Vec<_>>()).iter().map(|h| (h.kind, h.variant)).collect();
        assert_eq!(picked[0], (40, Variant::OverallBest));
        assert_ne!(picked[1], (40, Variant::OverallBest), "a tied player must not duplicate 1st place for the same stat");
    }

    #[test]
    fn mode_result_stats_and_highlights_match_native_indices() {
        use crate::game::match_roster::Stats;
        use crate::game::team::Team;
        let row = |team, stats| ResultRow { entity: LOCAL_PLAYER, profile: "", name: "", team, faction: 0, stats, level: 1, prestige_level: 0, is_prestiging: false, outfit: None, weapon: None };
        let rows = [
            row(Team::Alpha, Stats { tokens_collected: 14, time_as_hvt: 20, ..Stats::default() }),
            row(Team::Alpha, Stats { time_as_hvt: 45, ..Stats::default() }),
            row(Team::Bravo, Stats { capturing_time: 75, linear_capturing_time: 75, captures: 2, ..Stats::default() }),
            row(Team::Bravo, Stats { contesting_time: 35, escorting: 20, ..Stats::default() }),
        ];
        let picked: Vec<_> = highlights(&rows.iter().collect::<Vec<_>>()).iter().map(|h| (h.kind, h.variant, h.value)).collect();
        // TokensCollected (45, priority 581), TimeAsHighValueTarget (39, 580), CapturingTime (35, 580), ContestingTime (37, 580).
        assert_eq!(picked, [
            (45, Variant::OverallBest, 14.),
            (39, Variant::OverallBest, 45.),
            (35, Variant::OverallBest, 75.),
            (37, Variant::OverallBest, 35.),
        ]);
        // Verify write_result_row places every mode stat at its native PvPMatchResultStat float index.
        let build = season3();
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER, super::super::match_roster::LITERAL_NAME]);
        ids.add(&HIGHLIGHT_RULES.iter().map(|rule| rule.name.guid).collect::<Vec<_>>());
        let rich = row(Team::Alpha, Stats {
            kills: 10, player_kills: 0, deaths: 4, damage: 1200, damage_received: 500, assists: 3, score: 2500,
            headshot_kills: 2, savior_kills: 1, escorting: 42, capturing_time: 61, linear_capturing_time: 55,
            captures: 4, contesting_time: 18, tokens_collected: 12, token_denials: 3, time_as_hvt: 33,
            objective_score: 1400, offensive_kills: 5, defensive_kills: 6, healing_done: 320, survive_duration: 90,
            longest_streak: 4,
        });
        let h = highlights(&[&rich])[0];
        let mut w = Writer::with_ids(&ids);
        write_result_row(&mut w, build, &rich, h);
        let bytes = w.into_bytes();
        // Tail of write_result_row: 59 floats, level int (1 = zigzag 2), 34 ints (-1 = zigzag 1), 1 bool (0).
        let tail = 1 + build.layout.result_row_ints + 1; // 1 byte each for small zigzag ints & bool
        let floats_end = bytes.len() - tail;
        let floats_start = floats_end - RESULT_STATS * 4;
        let floats: Vec<f32> = bytes[floats_start..floats_end].chunks_exact(4)
            .map(|c| f32::from_le_bytes(c.try_into().unwrap())).collect();
        assert_eq!(floats[DAMAGE_DONE], 1200.);
        assert_eq!(floats[HEADSHOTS_DONE], 2.);
        assert_eq!(floats[HEALING_DONE], 320.);
        assert_eq!(floats[DEFENSIVE_KILLS], 6.);
        assert_eq!(floats[OFFENSIVE_KILLS], 5.);
        assert_eq!(floats[CAPTURE_POINTS_CAPTURED], 4.);
        assert_eq!(floats[SAVIOR_KILLS], 1.);
        assert_eq!(floats[CAPTURING_TIME], 61.);
        assert_eq!(floats[ESCORTING_TIME], 42.);
        assert_eq!(floats[CONTESTING_TIME], 18.);
        assert_eq!(floats[TROPHY_PICKED_UP], 12.);
        assert_eq!(floats[LINEAR_CONTROL_CAPTURING_TIME], 55.);
        assert_eq!(floats[SURVIVE_DURATION], 90.);
        assert_eq!(floats[GAME_MODE_OBJECTIVES], 1400.);
    }

    #[test]
    fn match_winners_list_the_native_teams_with_unset_flags() {
        for (build, delimiter) in [(crate::build::season2(), 274), (crate::build::season3(), 278)] {
            let message = crate::wire::Message::parse(&match_winners(build, &[super::super::team::Team::Bravo])).unwrap();
            assert_eq!((message.opcode, message.body), (delimiter, vec![1, 2, 0]));
        }
        let draw = crate::wire::Message::parse(&match_winners(crate::build::season3(), &[])).unwrap();
        assert_eq!(draw.body, vec![0, 0], "the bools pack into one byte");
    }

    #[test]
    fn mvp_ranks_total_score_ahead_of_kills_and_damage() {
        use super::super::match_roster::Stats;
        let more_kills = Stats { score: 800, kills: 8, damage: 900, deaths: 1, ..Stats::default() };
        let more_score = Stats { score: 1100, kills: 5, damage: 670, deaths: 4, ..Stats::default() };
        assert!(rank(&more_score) < rank(&more_kills));

        let tied_score = Stats { score: more_kills.score, ..more_score };
        assert!(rank(&more_kills) < rank(&tied_score));
    }

    #[test]
    fn match_results_match_the_original_reader() {
        // The native reader 266cd50 consumed the fixture completely: Alpha's row in team 0, Zwei's in team 1, with the
        // damage, received damage, deaths and kills stats, level 1, winner 0, MVP team 0 and local team 1. Alpha's
        // record holds the outfit at +616, the attachment list at +720 and the weapon at +736.
        use super::super::{match_roster::{LITERAL_NAME, Stats}, team::Team};
        let build = season3();
        let mode = build.matchmaking.modes.iter().find(|m| m.key == "tdm").unwrap();
        let map = build.matchmaking.maps.iter().find(|m| m.key == "arena").unwrap();
        let remote = Id { low: 0x30001, ..LOCAL_PLAYER };
        let outfit = Id::from_guid("75CD3A246164C60A0002FE07D651E680").unwrap(); // player_gear_fac001_char016_var001
        let g36 = crate::content::LoadoutWeapon { item_type: Id::from_guid("6945663662559D1C0002BC94AE29C372").unwrap(),
            modifiers: vec![Id::from_guid("6ACD23B05FCE7DD10003210DA8CCB4BE").unwrap()] }; // with a reflex sight
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, mode.id, mode.label, map.id, map.label, map.description, LITERAL_NAME, LOCAL_PLAYER, remote,
            outfit, g36.item_type, g36.modifiers[0]]);
        ids.add(&HIGHLIGHT_RULES.iter().map(|rule| rule.name.guid).collect::<Vec<_>>());
        let teams = [TeamLayout { name: "Alpha", capacity: 2, bots: &[] }, TeamLayout { name: "Bravo", capacity: 2, bots: &[] }];
        let rows = [
            ResultRow { entity: LOCAL_PLAYER, profile: "0b9a1d4e-4a5f-4c64-9a52-3f2f2d7f1c11", name: "Alpha", team: Team::Alpha, faction: 0,
                stats: Stats { kills: 3, deaths: 1, damage: 312, damage_received: 100, assists: 1, score: 500, longest_streak: 3, ..Stats::default() }, level: 1, prestige_level: 0, is_prestiging: false, outfit: Some(outfit), weapon: Some(&g36) },
            ResultRow { entity: remote, profile: "5c3e7a20-91d8-4b0e-8f61-2a7c9e4d6b02", name: "Zwei", team: Team::Bravo, faction: 0,
                stats: Stats { kills: 1, deaths: 3, damage: 140, damage_received: 312, ..Stats::default() }, level: 1, prestige_level: 0, is_prestiging: false, outfit: None, weapon: None },
        ];
        let results = Results { match_id: Id::NULL, mode, map, teams: &teams, score_limit: mode.rules.as_ref().unwrap().score_limit, scores: [3, 1],
            winners: &[Team::Alpha], local: Some(Team::Bravo), xp_before: 0, xp_after: 0, level_before: 0, level_after: 0, rows: &rows };
        let message = Message::parse(&match_results(build, &ids, &results)).unwrap();
        assert_eq!(message.opcode, 285);
        assert_eq!(message.body, fixture!("season3-match-results"));
        // The S2 reader (281, `1b21790`) consumes the same result completely: shorter row and trailer int arrays.
        let message = Message::parse(&match_results(season2(), &ids, &results)).unwrap();
        assert_eq!((message.opcode, message.body), (281, fixture!("season2-match-results")));
    }

    #[test]
    fn lobby_selection_limits_and_clearing_match_both_original_codecs_and_validators() {
        for (build, pending, selected, clear) in [
            (season2(), fixture!("season2-lobby-info-pending"), fixture!("season2-lobby-info-selected"), fixture!("season2-lobby-info-clear")),
            (season3(), fixture!("season3-lobby-info-pending"), fixture!("season3-lobby-info-selected"), fixture!("season3-lobby-info-clear")),
        ] {
            let mode = build.matchmaking.modes.iter().find(|m| m.key == "tdm").unwrap();
            let map = build.matchmaking.maps.iter().find(|m| m.key == "arena").unwrap();
            let mut ids = IdTable::default();
            ids.add(&[Id::NULL, mode.id, mode.label, map.id, map.label, map.description]);
            let teams = [TeamLayout { name: "Alpha", capacity: 2, bots: &[] }, TeamLayout { name: "Bravo", capacity: 2, bots: &[] }];
            for (map, teams, expected) in [(None, teams.as_slice(), pending), (Some(map), teams.as_slice(), selected), (None, &[], clear)] {
                let message = Message::parse(&lobby(build, &ids, mode, map, teams)).unwrap();
                assert_eq!(message.opcode, build.events.match_info);
                assert_eq!(message.body, expected);
            }
        }
    }

    #[test]
    fn practice_configuration_matches_the_native_serializers() {
        for (build, expected) in [(season3(), fixture!("season3-practice-match")),
                                  (season2(), fixture!("season2-practice-match"))] {
            // The frozen native captures used this ID table.
            let mut ids = IdTable::default();
            ids.add(&[Id::NULL, crate::content::get().map("ubermap_alpha").unwrap(), LOCAL_PLAYER]);
            ids.add(&practice_ids());
            let packet = Message::parse(&practice(build, &ids)).unwrap();
            assert_eq!(packet.opcode, build.events.match_info);
            assert_eq!(packet.body, expected);
        }
    }

    #[test]
    fn authored_tdm_info_scores_and_start_clocks_match_the_original_codecs_and_validators() {
        for (build, info, table, scores, selection, countdown, playing) in [
            (season2(), fixture!("season2-tdm-match-info"), fixture!("season2-tdm-durations-raw"), fixture!("season2-tdm-initial-scores-raw"),
                fixture!("season2-tdm-selection-clock-raw"), fixture!("season2-tdm-countdown-clock-raw"), fixture!("season2-tdm-ingame-clock-raw")),
            (season3(), fixture!("season3-tdm-match-info"), fixture!("season3-tdm-durations-raw"), fixture!("season3-tdm-initial-scores-raw"),
                fixture!("season3-tdm-selection-clock-raw"), fixture!("season3-tdm-countdown-clock-raw"), fixture!("season3-tdm-ingame-clock-raw")),
        ] {
            let mode = build.matchmaking.modes.iter().find(|m| m.key == "tdm").unwrap();
            let map = build.matchmaking.maps.iter().find(|m| m.key == "arena").unwrap();
            let rules = mode.rules.as_ref().unwrap();
            let mut ids = IdTable::default();
            ids.add(&[Id::NULL, mode.id, mode.label, map.id, map.label, map.description]);
            let teams = [TeamLayout { name: "Alpha", capacity: 2, bots: &[] }, TeamLayout { name: "Bravo", capacity: 2, bots: &[] }];
            assert_eq!(Message::parse(&match_definition(build, &ids, mode, Some(map), &teams, rules.score_limit, Id::NULL)).unwrap().body, info);
            assert_eq!(Message::parse(&durations(build, rules)).unwrap().body, table);
            assert_eq!(Message::parse(&initial_scores(build)).unwrap().body, scores);
            for (state, elapsed, expected) in [(GameModeState::FactionAndLoadoutSelection, 0, selection),
                (GameModeState::RoundStart, 0, countdown), (GameModeState::InGame, 5000, playing)] {
                let snapshot = super::super::match_world::Snapshot { state,
                    duration: Duration::from_millis(rules.state_durations_ms[state as usize]), elapsed: Duration::from_millis(elapsed),
                    paused: false, overtime: None };
                assert_eq!(Message::parse(&match_clock(build, &snapshot)).unwrap().body, expected);
            }
        }
    }

    #[test]
    fn overtime_matches_the_native_codec_in_each_meter_state() {
        use super::super::match_world::OvertimeSnapshot;
        for (meter, body) in [
            (Some(OvertimeSnapshot { progress: 1., depletion_rate: 0.2, paused: true }), fixture!("season3-overtime-held-raw")),
            (Some(OvertimeSnapshot { progress: 0.75, depletion_rate: 0.2, paused: false }), fixture!("season3-overtime-draining-raw")),
            (None, fixture!("season3-overtime-clear-raw")),
        ] {
            let frame = game_mode_overtime(season3(), meter);
            let message = Message::parse(&frame).unwrap();
            assert_eq!(message.opcode, 486);
            assert_eq!(message.body, body);
            assert!(game_mode_overtime(season2(), meter).is_empty());
        }
    }

    #[test]
    fn round_info_matches_the_native_codec_with_one_completed_round() {
        use super::super::match_world::RoundResult;
        let completed = [RoundResult {
            duration: Duration::from_secs(270), elapsed: Duration::from_secs(72), winner: Some(Team::Bravo), scores: [100, 0],
        }];
        let frame = round_info(season3(), &completed, Some(Duration::from_secs(180)));
        let message = Message::parse(&frame).unwrap();
        assert_eq!(message.opcode, 271);
        assert_eq!(message.body, fixture!("season3-round-info-raw"));
        assert!(round_info(season2(), &completed, None).is_empty());
    }

    #[test]
    fn elimination_notifications_use_live_id_indices_and_signed_values() {
        use EliminationNotice::*;
        let build = season3();
        let mut ids = IdTable::default();
        let agent = super::super::world::LOCAL_PLAYER;
        ids.add(&[Id::NULL, agent]);
        for (notice, body) in [
            (DrawCount(2), &[96, 0, 0, 4][..]),
            (MatchDraw, &[72, 0, 0, 0][..]),
            (RoundEnd, &[76, 0, 0, 0][..]),
            (Knockout(agent), &[150, 1, 1, 0, 0][..]),
        ] {
            let frame = elimination_notification(build, &ids, notice);
            let message = Message::parse(&frame).unwrap();
            assert_eq!(message.opcode, 471);
            assert_eq!(message.body, body);
        }
        assert!(elimination_notification(season2(), &ids, DrawCount(2)).is_empty());
    }

    #[test]
    fn pregame_phases_match_both_original_encoders_decoders_and_validators() {
        for (build, fixtures) in [
            (season2(), [fixture!("season2-tdm-phase-5-raw"), fixture!("season2-tdm-phase-6-raw"),
                fixture!("season2-tdm-phase-7-raw"), fixture!("season2-tdm-phase-10-raw")]),
            (season3(), [fixture!("season3-tdm-phase-5-raw"), fixture!("season3-tdm-phase-6-raw"),
                fixture!("season3-tdm-phase-7-raw"), fixture!("season3-tdm-phase-10-raw")]),
        ] {
            for (state, expected) in [GameModeState::LoadoutSelection, GameModeState::MapIntro,
                GameModeState::PreGamePlayerPresentation, GameModeState::PlayerPreparation].into_iter().zip(fixtures) {
                let packet = Message::parse(&game_mode_state(build, state, Duration::from_secs(10), Duration::ZERO)).unwrap();
                assert_eq!(packet.body, expected);
            }
        }
    }

    #[test]
    fn game_mode_states_match_both_native_serializers_and_decoders() {
        // The layout both native codecs round-tripped: state, duration, time left, accumulated
        // pause time, pause flag. A full InGame time left was applied live.
        let hour = Duration::from_secs(3600);
        for build in all() {
            for (state, limit, expected) in [(GameModeState::FactionAndLoadoutSelection, Duration::ZERO, "1000000000"),
                                             (GameModeState::InGame, hour, "1680bab70380bab7030000")] {
                let packet = Message::parse(&game_mode_state(build, state, limit, Duration::ZERO)).unwrap();
                assert_eq!(packet.opcode, build.events.game_mode_state);
                assert_eq!(hex::encode(&packet.body), expected);
            }
        }
    }

    #[test]
    fn a_new_time_left_extends_the_duration_by_the_played_time() {
        let packet = Message::parse(&game_mode_state(season2(), GameModeState::InGame, Duration::from_secs(900),
            Duration::from_secs(300))).unwrap();
        // InGame, duration 900000 ms, time left 600000 ms, played 300000 ms, not paused.
        assert_eq!(hex::encode(&packet.body), "16c0ee6d809f49c0cf2400");
    }
}
