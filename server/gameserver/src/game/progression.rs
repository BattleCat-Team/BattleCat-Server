//! Player progression, weapon progression, career statistics, badges/challenges and last match results.
//! Values are loaded from `data/content/progression.json` (extracted from game assets).

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::OnceLock;

use anyhow::Context;
use serde::Deserialize;

use crate::backend::{ProgressionData, SavedMatchResult};
use crate::build::Build;
use crate::content;
use crate::wire::{Id, IdTable, Writer};

use super::events;
use super::match_info::{self, ResultRow, Results};
use super::match_roster::Stats;
use super::playlists::TeamLayout;
use super::team::Team;
use super::world::LOCAL_PLAYER;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlayerXpConfig {
    pub xp_type_index: usize,
    pub prestige_xp_type_index: usize,
    pub base: i32,
    pub per_level: i32,
    pub match_completion_bonus: i32,
    pub match_win_bonus: i32,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WeaponXpEvents {
    pub kill: u32,
    pub damage_assist: u32,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WeaponXpBonuses {
    pub savior: u32,
    pub offensive: u32,
    pub defensive: u32,
    pub kill_streak: u32,
    pub high_value_target: u32,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WeaponXpConfig {
    pub base: u32,
    pub growth: u32,
    pub events: WeaponXpEvents,
    pub bonuses: WeaponXpBonuses,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CareerStatsConfig {
    pub player_level: Id,
    pub xp_gained: Id,
    pub time_played: Id,
    pub time_played_alive: Id,
    pub wins: Id,
    pub win_loss_ratio: Id,
    pub kill_death_ratio: Id,
    pub score_per_minute: Id,
    pub damage_per_minute: Id,
    pub mmr_skill_rating: Id,
    pub damage_dealt: Id,
    pub faction_time_played: HashMap<String, Id>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProgressionConfig {
    pub player_xp: PlayerXpConfig,
    pub weapon_xp: WeaponXpConfig,
    pub career_stats: CareerStatsConfig,
    pub weapon_medals: HashMap<Id, HashMap<MedalCondition, WeaponMedal>>,
    pub character_mastery: HashMap<Id, CharacterMastery>,
    badges: Vec<Badge>,
    legacy_challenges: Vec<LegacyChallenge>,
    daily_challenges: DailyChallenges,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LegacyChallenge {
    group_uid: Id,
    challenge_uid: Id,
    stat_uid: Id,
    threshold: u32,
    opt_in: bool,
    reward_store_uids: Vec<Id>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DailyChallenges {
    group_uid: Id,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MedalCondition {
    Hipfire,
    Pointblank,
    Longshot,
    Headshot,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WeaponMedal {
    challenge_uid: Id,
    pub stat_uid: Id,
    pub threshold: u32,
    pub xp_reward: u32,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CharacterMastery {
    pub level_stat: Id,
    rewards: Vec<MasteryReward>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MasteryReward {
    challenge_uid: Id,
    group_uid: Id,
    level: u32,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Badge {
    challenge_uid: Id,
    group_uid: Id,
    stat_uid: Id,
    threshold: u32,
    reward_store_uid: Id,
}

pub const CHARACTER_XP_PER_LEVEL: u32 = 1500;

/// Authored badge GameplayStatisticInstance UIDs from `bc_badge_statistics.juice`
/// mapped to authoritative match counters in the gameserver.
pub const BADGE_STAT_BIG_HEAD: &str = "7CDDB1A866FEF0560002C4CB44242739"; // Headshot kills (10/100/500)
pub const BADGE_STAT_LONG_FLIGHT: &str = "7CDDB1A867002DE00002C4CD4971D672"; // Longshot kills (10/100/500)
pub const BADGE_STAT_ON_THE_GO: &str = "7CDDB1A8670038EF0002C505970CAB8A"; // Hipfire kills (10/100/500)
pub const BADGE_STAT_POST_MORTAL: &str = "61060A696705A9FE0002C52B4AB33357"; // Afterlife kills (1/5/10)
pub const BADGE_STAT_YOURE_WELCOME: &str = "61060A696705AE100002C53544FF2FCA"; // Savior kills (10/50/100)
pub const BADGE_STAT_BFFS: &str = "61060A6966FF33810002C4F1D58D5F97"; // Healing done (500/750/1000)
pub const BADGE_STAT_CAKE_WALK: &str = "61060A696705AFD60002C54AB60C6ADC"; // Objective time seconds (300/1500/2700)

/// Collects per-match badge GameplayStatistic deltas from authoritative match stats and
/// event-driven counters (longshot, hipfire, afterlife kills) for backend persistence.
pub fn match_badge_deltas(stats: &Stats, event_counts: &HashMap<&'static str, u32>) -> HashMap<String, u32> {
    let mut deltas = HashMap::new();
    let mut add = |uid: &str, amount: i32| {
        if amount > 0 {
            *deltas.entry(uid.to_owned()).or_insert(0) += amount as u32;
        }
    };
    add(BADGE_STAT_BIG_HEAD, stats.headshot_kills);
    add(BADGE_STAT_YOURE_WELCOME, stats.savior_kills);
    add(BADGE_STAT_BFFS, stats.healing_done);
    let objective_seconds = stats.escorting
        .saturating_add(stats.capturing_time)
        .saturating_add(stats.linear_capturing_time)
        .saturating_add(stats.contesting_time);
    add(BADGE_STAT_CAKE_WALK, objective_seconds);
    for (&uid, &count) in event_counts {
        if count > 0 {
            *deltas.entry(uid.to_owned()).or_insert(0) += count;
        }
    }
    deltas
}

/// GameplayStatistic UIDs the daily (`bc_daily_challenge_*`) and legacy (`bc_legacy_challenge_*`)
/// challenges count.
pub mod challenge_stat {
    pub const KILLS: &str = "D79337625B58BF7B00019D9CB2B2FBA0";
    pub const ASSISTS: &str = "ACDD50D46448F95E0002BF027778421E";
    pub const DAMAGE: &str = "61060A6966C3BA640002C4931CC1B807";
    pub const HEADSHOT_KILLS: &str = "ACDD50D4642D4EA50001E35FF5F3FC5F";
    pub const HEALING: &str = "ACEDA4C5643962650002BEFCAB4E5D2D";
    pub const MELEE_KILLS: &str = "D79337625C07F47A000319CD526567A6";
    pub const DEVICE_KILLS: &str = "D79337625C05841700031719C66F1084";
    pub const GADGET_KILLS: &str = "51BA9EBC62F6BBCF00043DD407E4A6C3";
    pub const KILL_SPREES: &str = "D79337625BECA532000333309A324EC3";
    pub const MATCHES_COMPLETED: &str = "D79337625C012FD500033044DBE0C31B";
    pub const MATCHES_WON: &str = "D79337625B74732E0001CEC8CEB30F91";
    pub const POSITIVE_KD_MATCHES: &str = "D79337625B870EC50002299CE963B4FF";
    pub const OBJECTIVE_SCORE: &str = "1920B4A06081F24C0002E2DEF34098E3";
}

/// The weapon class statistics a kill or damage counts toward.
#[derive(Default)]
struct ClassStats {
    kills: Option<&'static str>,
    headshot_kills: Option<&'static str>,
    longshot_kills: Option<&'static str>,
    hipfire_kills: Option<&'static str>,
    pointblank_kills: Option<&'static str>,
    damage: Option<&'static str>,
}

fn class_stats(group: crate::content::WeaponGroup) -> ClassStats {
    use crate::content::WeaponGroup::*;
    match group {
        AssaultRifle => ClassStats { kills: Some("51BA9EBC62F6B7910003B7AB746B5438"),
            headshot_kills: Some("D00ECC62634D80AF0004911A53CC9F73"), longshot_kills: Some("D00ECC62634D89950004910CD7410348"),
            damage: Some("AAC2F696634D9A2B0004900DC4B7BF09"), ..ClassStats::default() },
        SubMachinegun => ClassStats { kills: Some("51BA9EBC62F6B7A20003B9C0D647BF32"),
            hipfire_kills: Some("AABFB299634D719F00060FAC8D35C24B"), pointblank_kills: Some("D00ECC62634E74740004910F007FB1F6"),
            damage: Some("AAC2F696634D9C3500049010DB163E09"), ..ClassStats::default() },
        LightMachinegun => ClassStats { kills: Some("51BA9EBC62F6B7B40003BBDA90BACABF"),
            damage: Some("AAC2F696634E426D0004900D298CF144"), ..ClassStats::default() },
        Rifle => ClassStats { kills: Some("51BA9EBC62F6BB13000426FE4666F087"),
            longshot_kills: Some("D00ECC62634EAE92000491092279DA67"), ..ClassStats::default() },
        SniperRifle => ClassStats { kills: Some("51BA9EBC62F6BB280004298AFF8DB47A"), ..ClassStats::default() },
        Shotgun => ClassStats { kills: Some("51BA9EBC62F6BAFA0004240CE569F023"),
            hipfire_kills: Some("AABFB299634D71A600060FAE7B9B62CA"), pointblank_kills: Some("D00ECC62634E748E00049111C98B9917"),
            ..ClassStats::default() },
        Pistol => ClassStats { kills: Some("51BA9EBC62F6BBB000043A169558FE76"),
            pointblank_kills: Some("D00ECC62634E742C0004910D4C34FEE3"), damage: Some("AAC2F696634E4380000490111CC91A12"),
            ..ClassStats::default() },
    }
}

/// How a kill happened, for its challenge statistics.
pub struct Kill {
    pub weapon: Id,
    pub melee: bool,
    pub headshot: bool,
    /// Shooter-to-impact distance; None for kills without a shot (burns).
    pub range: Option<f32>,
    pub aiming: bool,
    pub streak: i32,
}

/// The challenge statistics one kill counts toward. Longshot and point-blank use the weapon medal ranges.
pub fn kill_challenge_stats(kill: &Kill) -> Vec<&'static str> {
    let content = crate::content::get();
    let mut stats = vec![challenge_stat::KILLS];
    if kill.headshot { stats.push(challenge_stat::HEADSHOT_KILLS); }
    if kill.streak == 3 { stats.push(challenge_stat::KILL_SPREES); }
    if kill.melee {
        stats.push(challenge_stat::MELEE_KILLS);
    } else if let Some(group) = content.weapon_group(kill.weapon) {
        let class = class_stats(group);
        let range = kill.range.unwrap_or(f32::NAN);
        stats.extend([
            class.kills,
            class.headshot_kills.filter(|_| kill.headshot),
            class.longshot_kills.filter(|_| range >= 30.),
            class.pointblank_kills.filter(|_| range <= 5.),
            class.hipfire_kills.filter(|_| kill.range.is_some() && !kill.aiming),
        ].into_iter().flatten());
    } else if content.ammo(kill.weapon).is_some() {
        // Gadgets are the loadout items with ammunition but no weapon group.
        stats.extend([challenge_stat::DEVICE_KILLS, challenge_stat::GADGET_KILLS]);
    }
    stats
}

/// The weapon class damage statistic of a weapon, if its class has one.
pub fn class_damage_stat(weapon: Id) -> Option<&'static str> {
    class_stats(crate::content::get().weapon_group(weapon)?).damage
}

/// The "complete a match in <mode>" statistic of a mode key.
fn mode_completed_stat(mode: &str) -> Option<&'static str> {
    Some(match mode {
        "tdm" => "02EAB4C26686AAA40002C3DC0414B3F7",
        "domination" => "02F480B96560CF250002C0DB1265CDA7",
        "occupy" => "02F480B96560CF4C0002C0DE1C81CBB9",
        "escort" => "02F480B96560CEE60002C0D553AA2F6C",
        "zone-control" => "02F480B96560CEE60002C0D8D6D17CD0",
        "capture-the-flag" => "02F480B96560D0450002C0E4353E6052",
        "hot-shot" => "02F480B96560CF890002C0E1E0A65A5A",
        "tilt" => "02EAB4C26686AAB70002C3DD73ADD0AF",
        "bomb" => "9B1FC55366214A77000436FDF2ADBBA0",
        _ => return None,
    })
}

/// The match statistics daily challenges count, added to a completed match's deltas.
pub fn add_match_challenge_deltas(deltas: &mut HashMap<String, u32>, stats: &Stats, won: bool, mode: &str) {
    let mut add = |uid: &str, amount: i32| {
        if amount > 0 {
            *deltas.entry(uid.to_owned()).or_insert(0) += amount as u32;
        }
    };
    add(challenge_stat::ASSISTS, stats.assists);
    add(challenge_stat::DAMAGE, stats.damage);
    add(challenge_stat::HEALING, stats.healing_done);
    add(challenge_stat::OBJECTIVE_SCORE, stats.objective_score);
    add(challenge_stat::MATCHES_COMPLETED, 1);
    add(challenge_stat::MATCHES_WON, i32::from(won));
    add(challenge_stat::POSITIVE_KD_MATCHES, i32::from(stats.kills > stats.deaths));
    if let Some(stat) = mode_completed_stat(mode) {
        add(stat, 1);
    }
}

static CONFIG: OnceLock<ProgressionConfig> = OnceLock::new();

pub fn config() -> &'static ProgressionConfig {
    CONFIG.get_or_init(|| {
        let dir = std::env::var("XD_DATA_DIR").ok().filter(|v| !v.is_empty())
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data"));
        let path = dir.join("content/progression.json");
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("missing {}", path.display()))
            .expect("progression.json");
        serde_json::from_str(&text)
            .with_context(|| format!("invalid {}", path.display()))
            .expect("valid progression.json")
    })
}

/// BattleCatXP curve from `xpsystem.rejuice`: XP to advance from `level` = base + perLevel * level.
pub fn player_level_from_xp(total_xp: i32) -> i32 {
    let cfg = &config().player_xp;
    let mut level = 1;
    let mut remaining = total_xp.max(0);
    loop {
        let needed = cfg.base + cfg.per_level * level;
        if remaining < needed { break; }
        remaining -= needed;
        level += 1;
    }
    level
}

/// Weapon XP curve from `weapon_progression.juice`: flat 1500 XP per level.
pub fn weapon_level_from_xp(total_xp: u32) -> u32 {
    let cfg = &config().weapon_xp;
    if cfg.growth == 0 {
        return 1 + total_xp / cfg.base.max(1);
    }
    let mut level = 1;
    let mut remaining = total_xp;
    loop {
        let needed = cfg.base + cfg.growth * (level - 1);
        if remaining < needed { break; }
        remaining -= needed;
        level += 1;
    }
    level
}

/// Fractional weapon level (`1.0 + xp / 1500.0` when `growth == 0`).
/// The client's `GetWeaponLevel` reads the fractional part to fill the circular XP bar around the
/// weapon level icon (`sub_7FF72D34F9E0`) and truncates `(int)(v + 0.001)` for the integer level (`sub_7FF72D34FB20`).
pub fn weapon_level_float(total_xp: u32) -> f32 {
    let cfg = &config().weapon_xp;
    let base = cfg.base.max(1);
    if cfg.growth == 0 {
        return 1.0 + (total_xp as f32) / (base as f32);
    }
    let mut level = 1u32;
    let mut remaining = total_xp;
    loop {
        let needed = base + cfg.growth * (level - 1);
        if remaining < needed {
            return (level as f32) + (remaining as f32) / (needed as f32);
        }
        remaining -= needed;
        level += 1;
    }
}

/// One GameplayStatistics entry for S3 events 23/24 (S2 20/21).
pub struct StatEntry {
    pub stat: Id,
    pub value: u32,
    pub history: Vec<u32>,
}

/// Encodes S3 event 23 (S2 20) — full initial GameplayStatistics sync (career stats, skill rating,
/// faction playtime, and badge/challenge statistics).
pub fn gameplay_statistics_initial(build: &Build, ids: &mut IdTable, progression: &ProgressionData) -> Vec<u8> {
    let Some(opcode) = build.events.gameplay_statistics_initial else { return Vec::new(); };
    let cs = &config().career_stats;
    let mut entries = Vec::new();

    // Core career stats (precision 2 stats are scaled by 100 per career_statistics.juice).
    entries.push(StatEntry { stat: cs.player_level, value: progression.level.max(1) as u32, history: Vec::new() });
    entries.push(StatEntry { stat: cs.xp_gained, value: progression.xp.max(0) as u32, history: Vec::new() });
    entries.push(StatEntry { stat: cs.time_played, value: progression.playtime_seconds, history: Vec::new() });
    entries.push(StatEntry { stat: cs.time_played_alive, value: progression.playtime_seconds, history: Vec::new() });
    entries.push(StatEntry { stat: cs.wins, value: progression.wins, history: Vec::new() });
    entries.push(StatEntry { stat: cs.damage_dealt, value: progression.damage, history: Vec::new() });

    let wlr_hist: Vec<u32> = progression.stat_history.iter().map(|h| h.wlr).collect();
    let kdr_hist: Vec<u32> = progression.stat_history.iter().map(|h| h.kdr).collect();
    let spm_hist: Vec<u32> = progression.stat_history.iter().map(|h| h.spm).collect();
    let dpm_hist: Vec<u32> = progression.stat_history.iter().map(|h| h.dpm).collect();
    let mmr_hist: Vec<u32> = progression.stat_history.iter().map(|h| h.mmr as u32).collect();

    entries.push(StatEntry {
        stat: cs.win_loss_ratio,
        value: (progression.wlr * 100.0).round().max(0.0) as u32,
        history: wlr_hist,
    });
    entries.push(StatEntry {
        stat: cs.kill_death_ratio,
        value: (progression.kdr * 100.0).round().max(0.0) as u32,
        history: kdr_hist,
    });
    entries.push(StatEntry {
        stat: cs.score_per_minute,
        value: (progression.spm * 100.0).round().max(0.0) as u32,
        history: spm_hist,
    });
    entries.push(StatEntry {
        stat: cs.damage_per_minute,
        value: (progression.dpm * 100.0).round().max(0.0) as u32,
        history: dpm_hist,
    });
    entries.push(StatEntry {
        stat: cs.mmr_skill_rating,
        value: progression.skill_rating as u32,
        history: mmr_hist,
    });

    // Per-faction playtime
    for (faction, &seconds) in &progression.faction_playtime {
        if let Some(&stat) = cs.faction_time_played.get(faction) {
            entries.push(StatEntry { stat, value: seconds, history: Vec::new() });
        }
    }

    // Tracked badge / challenge stats
    for (&stat, &value) in &progression.stats {
        entries.push(StatEntry { stat, value, history: Vec::new() });
    }
    if build.events.weapon_level_up.is_some() {
        for (&character, &xp) in &progression.character_xp {
            if let Some(mastery) = config().character_mastery.get(&character) {
                entries.push(StatEntry { stat: mastery.level_stat, value: character_level(xp), history: Vec::new() });
            }
        }
    }

    encode_stats(build, ids, opcode, &entries)
}

fn encode_stats(build: &Build, ids: &mut IdTable, opcode: u16, entries: &[StatEntry]) -> Vec<u8> {
    if entries.is_empty() { return Vec::new(); }
    let stat_ids: Vec<Id> = entries.iter().map(|e| e.stat).collect();
    let mut frames = events::announce(build, ids, &stat_ids);
    let mut w = Writer::with_ids(ids);
    w.uint(entries.len() as u32);
    for entry in entries {
        w.id(entry.stat);
        w.uint(entry.value);
        w.uint(entry.history.len() as u32);
        for &h in &entry.history {
            w.uint(h);
        }
        w.uint(0); // breakdown map
    }
    frames.extend(w.into_message(opcode));
    frames
}

/// Encodes S3 event 47 (S2 44) — Weapon XP and weapon level map sync (`sub_7FF72D1CD860`).
pub fn weapon_xp_sync(build: &Build, ids: &mut IdTable, entity: Id, progression: &ProgressionData) -> Vec<u8> {
    let Some(opcode) = build.events.weapon_xp_sync else { return Vec::new(); };
    if progression.weapons.is_empty() { return Vec::new(); }
    let mut weapons: Vec<(Id, u32, f32)> = progression.weapons.iter()
        .map(|(&id, w)| (id, w.xp, weapon_level_float(w.xp).max(w.level.max(1) as f32)))
        .collect();
    weapons.sort_by_key(|(id, _, _)| id.to_guid());

    let mut needed = vec![entity];
    needed.extend(weapons.iter().map(|(id, _, _)| *id));
    let mut frames = events::announce(build, ids, &needed);

    let mut w = Writer::with_ids(ids);
    w.id(entity);
    w.uint(weapons.len() as u32);
    for (weapon_uid, xp, level_f) in weapons {
        w.id(weapon_uid);
        w.uint(xp);
        w.float(level_f);
        w.uint(0);
        w.uint(0);
        w.uint(0);
        w.float(level_f);
        w.uint(0);
    }
    w.uint(0); // removed weapons list
    frames.extend(w.into_message(opcode));
    frames
}

/// Top `myMasteryLevel` (gold) in `faction_character_mastery_levels.juice`; Get Character Max Level maps it
/// through `22ea210` to `CHARACTER_MAX_LEVEL`.
pub const CHARACTER_MASTERY_TIER: i32 = 3;
/// Highest level of the top mastery tier in `faction_character_mastery_levels.juice` (bronze 1 → level 100,
/// silver 2 → 200, gold 3 → 300).
pub const CHARACTER_MAX_LEVEL: u32 = 300;

/// Faction mastery level shown for a character's saved XP (`myXPToCharacterLevel` 1500 in `xpsystem.rejuice`).
/// The client's `Get Character Starting XP For Level` (`2300050`) is `1500 * L`, so level `L` starts at `1500 * L`.
pub fn character_level(xp: u32) -> u32 {
    (xp / CHARACTER_XP_PER_LEVEL).min(CHARACTER_MAX_LEVEL)
}

/// Encodes S3 event 572 — the local agent's character XP map (handler `17f8ee0`, store `12012a0`,
/// codec `2246b00`). The component at agent +3112 holds 40-byte entries keyed by character UID; its
/// value (`2245290`) is XP, level and a third counter, each an unsigned varint. Faction mastery
/// reads XP through `1086060` and level through `1085d10`. A trailing list removes characters.
pub fn character_xp_sync(build: &Build, ids: &mut IdTable, entity: Id, progression: &ProgressionData) -> Vec<u8> {
    let Some(opcode) = build.events.character_xp_sync else { return Vec::new(); };
    if progression.character_xp.is_empty() { return Vec::new(); }
    let mut characters: Vec<(Id, u32)> = progression.character_xp.iter().map(|(&id, &xp)| (id, xp)).collect();
    characters.sort_by_key(|(id, _)| id.to_guid());

    let mut needed = vec![entity];
    needed.extend(characters.iter().map(|(id, _)| *id));
    let mut frames = events::announce(build, ids, &needed);

    let mut w = Writer::with_ids(ids);
    w.id(entity);
    w.uint(characters.len() as u32);
    for (character, xp) in characters {
        w.id(character);
        w.uint(xp);
        w.uint(character_level(xp));
        w.uint(0);
    }
    w.uint(0); // removed characters
    frames.extend(w.into_message(opcode));
    frames
}

/// Encodes S3 event 505 — Character Level Up HUD achievement popup (`sub_7FF72D295AC0` -> `sub_7FF72C8430D0` -> `sub_7FF72CBBCED0`).
pub fn character_level_up(build: &Build, ids: &mut IdTable, character_uid: Id, new_level: i32) -> Vec<u8> {
    let Some(opcode) = build.events.character_level_up else { return Vec::new(); };
    let mut frames = events::announce(build, ids, &[character_uid]);
    let mut w = Writer::with_ids(ids);
    w.id(character_uid);
    w.int(new_level);
    frames.extend(w.into_message(opcode));
    frames
}

/// Encodes S3 event 506 — Weapon Level Up HUD achievement popup (`sub_7FF72D37A9A0` -> `sub_7FF72CBC4A20`).
pub fn weapon_level_up(build: &Build, ids: &mut IdTable, weapon_uid: Id, new_level: i32) -> Vec<u8> {
    let Some(opcode) = build.events.weapon_level_up else { return Vec::new(); };
    let mut frames = events::announce(build, ids, &[weapon_uid]);
    let mut w = Writer::with_ids(ids);
    w.id(weapon_uid);
    w.int(new_level);
    frames.extend(w.into_message(opcode));
    frames
}

/// Encodes S3 event 440 (S2 439) — Player XP and level update (`sub_7FF72D1CD9B0`).
pub fn xp_update(build: &Build, ids: &mut IdTable, entity: Id, xp_gained: i32, character_xp: i32, total_xp: i32, level: i32, xp_type: i32) -> Vec<u8> {
    let Some(opcode) = build.events.xp_update else { return Vec::new(); };
    let mut frames = events::announce(build, ids, &[entity, Id::NULL]);
    let mut w = Writer::with_ids(ids);
    w.id(entity);
    w.id(Id::NULL);
    w.int(xp_gained);
    w.int(character_xp);
    w.int(total_xp);
    w.int(level);
    w.int(xp_type);
    w.int(0); // reason: Default
    w.raw(&[0; 16]);
    w.uint(0);
    frames.extend(w.into_message(opcode));
    frames
}

#[derive(Clone, Copy)]
#[repr(i32)]
enum ChallengeCategory {
    Daily = 0,
    Legacy = 5,
    Badge = 4,
    WeaponMedal = 8,
    FactionMastery = 9,
}

struct ChallengeStatus {
    uid: Id,
    group: Id,
    category: ChallengeCategory,
    progress: u32,
    threshold: u32,
    completed: bool,
    /// `ChallengeDifficulty` (+56); None sends the threshold, as before dailies.
    difficulty: Option<i32>,
    /// The player opted in to the challenge's group (+83, the challenge's +81).
    opted_in: bool,
    /// A group's start and end, in Unix seconds.
    window: (u32, u32),
}

impl ChallengeStatus {
    fn new(uid: Id, group: Id, category: ChallengeCategory, progress: u32, threshold: u32, completed: bool) -> Self {
        Self { uid, group, category, progress, threshold, completed, difficulty: None, opted_in: false, window: (0, 0) }
    }
}

/// Native challenge catalog and completion update (S3 event 19, S2 event 16).
fn challenge_status(build: &Build, ids: &mut IdTable, statuses: &[ChallengeStatus], silent: bool) -> Vec<u8> {
    let Some(opcode) = build.events.challenge_status else { return Vec::new(); };
    if statuses.is_empty() { return Vec::new(); }
    let mut announced = vec![Id::NULL];
    announced.extend(statuses.iter().flat_map(|status| [status.uid, status.group]));
    let mut frames = events::announce(build, ids, &announced);
    let mut w = Writer::with_ids(ids);
    w.uint(statuses.len() as u32);
    for status in statuses {
        let is_group = status.group == Id::NULL && silent;
        w.id(status.uid); // Runtime ID
        w.id(status.group);
        w.id(status.uid); // Authored asset ID
        w.byte(1 | if status.completed { 4 } else { 0 });
        w.int(status.progress.min(i32::MAX as u32) as i32);
        w.int(status.difficulty.unwrap_or(status.threshold as i32));
        w.int(status.threshold as i32); // Runtime threshold (+32): the challenge widget shows it as the goal (`13677e0`).
        w.int(status.category as i32);
        w.int(i32::from(status.completed));
        w.boolean(false);
        w.boolean(silent);
        w.boolean(is_group);
        w.boolean(status.opted_in);
        if is_group {
            w.uint(0); // Nested records are sent individually.
            w.uint(status.window.0);
            w.uint(status.window.1);
        } else {
            w.boolean(false);
        }
    }
    frames.extend(w.into_message(opcode));
    frames
}

pub fn challenge_catalog(build: &Build, ids: &mut IdTable, progression: &ProgressionData, owned: &[Id]) -> Vec<u8> {
    let mut groups = HashSet::new();
    let mut statuses = Vec::new();
    for badge in &config().badges {
        let category = ChallengeCategory::Badge;
        let mut progress = progression.stats.get(&badge.stat_uid).copied().unwrap_or(0);
        if owned.contains(&badge.reward_store_uid) {
            progress = progress.max(badge.threshold);
        }
        if groups.insert(badge.group_uid) {
            statuses.push(ChallengeStatus::new(badge.group_uid, Id::NULL, category, 0, 0, false));
        }
        statuses.push(ChallengeStatus::new(badge.challenge_uid, badge.group_uid, category, progress, badge.threshold, progress >= badge.threshold));
    }
    if build.codec == crate::build::Codec::Season3 {
        let mut characters: Vec<_> = config().character_mastery.iter().collect();
        characters.sort_by_key(|(character, _)| character.to_guid());
        for (character, mastery) in characters {
            let level = character_level(progression.character_xp.get(character).copied().unwrap_or(0));
            let category = ChallengeCategory::FactionMastery;
            for reward in &mastery.rewards {
                let completed = level >= reward.level;
                statuses.push(ChallengeStatus::new(reward.group_uid, Id::NULL, category, level, reward.level, completed));
                statuses.push(ChallengeStatus::new(reward.challenge_uid, reward.group_uid, category, level, reward.level, completed));
            }
        }
    }
    if build.codec == crate::build::Codec::Season3 {
        statuses.extend(legacy_statuses(progression, owned));
        statuses.extend(daily_statuses(progression));
    }
    challenge_status(build, ids, &statuses, true)
}

/// The legacy unlock groups: opt-in groups count earned XP while active, the others a lifetime statistic.
fn legacy_statuses(progression: &ProgressionData, owned: &[Id]) -> Vec<ChallengeStatus> {
    let category = ChallengeCategory::Legacy;
    config().legacy_challenges.iter().flat_map(|legacy| {
        let earned = if legacy.opt_in { progression.legacy_progress.get(&legacy.group_uid) }
            else { progression.stats.get(&legacy.stat_uid) };
        let unlocked = !legacy.reward_store_uids.is_empty() && legacy.reward_store_uids.iter().all(|uid| owned.contains(uid));
        let progress = earned.copied().unwrap_or(0).max(if unlocked { legacy.threshold } else { 0 }).min(legacy.threshold);
        let completed = progress >= legacy.threshold;
        let mut challenge = ChallengeStatus::new(legacy.challenge_uid, legacy.group_uid, category, progress, legacy.threshold, completed);
        challenge.opted_in = progression.legacy_opted_in == Some(legacy.group_uid);
        [ChallengeStatus::new(legacy.group_uid, Id::NULL, category, 0, 0, completed), challenge]
    }).collect()
}

/// The period's daily challenges under the daily pool's group.
fn daily_statuses(progression: &ProgressionData) -> Vec<ChallengeStatus> {
    if progression.daily_challenges.is_empty() { return Vec::new(); }
    let category = ChallengeCategory::Daily;
    let group_uid = config().daily_challenges.group_uid;
    let mut group = ChallengeStatus::new(group_uid, Id::NULL, category, 0, 0, false);
    group.window = (progression.daily_start, progression.daily_end);
    let mut statuses = vec![group];
    statuses.extend(progression.daily_challenges.iter().map(|daily| {
        let mut status = ChallengeStatus::new(daily.challenge_uid, group_uid, category, daily.progress, daily.threshold, daily.completed);
        status.difficulty = Some(daily.difficulty as i32);
        status
    }));
    statuses
}

/// The legacy challenges of `groups` after an opt-in change, with their opted-in flags.
pub fn legacy_update(build: &Build, ids: &mut IdTable, progression: &ProgressionData, owned: &[Id], groups: &[Id]) -> Vec<u8> {
    let statuses: Vec<_> = legacy_statuses(progression, owned).into_iter()
        .filter(|status| groups.contains(&status.group)).collect();
    challenge_status(build, ids, &statuses, true)
}

pub fn weapon_medal_completions(build: &Build, ids: &mut IdTable, medals: &[&WeaponMedal]) -> Vec<u8> {
    let statuses: Vec<_> = medals.iter().map(|medal| ChallengeStatus::new(medal.challenge_uid, Id::NULL, ChallengeCategory::WeaponMedal, medal.threshold, medal.threshold, true)).collect();
    challenge_status(build, ids, &statuses, false)
}

/// Replays the player's persisted last match result on menu join (S3 event 285 / S2 281),
/// populating the Profile -> Last Match Results screen.
pub fn saved_match_results(build: &Build, ids: &mut IdTable, local_profile: &str, saved: &SavedMatchResult) -> Vec<u8> {
    let Some(mode) = build.matchmaking.modes.iter().find(|m| m.key == saved.mode_key) else { return Vec::new(); };
    let Some(map) = build.matchmaking.maps.iter().find(|m| m.key == saved.map_key) else { return Vec::new(); };
    let capacity = (saved.capacity / 2).max(1) as i32;
    let teams = [
        TeamLayout { name: "Alpha", capacity, bots: &[] },
        TeamLayout { name: "Bravo", capacity, bots: &[] },
    ];
    let winners: Vec<Team> = saved.winners.iter().filter_map(|&t| match t {
        0 => Some(Team::Alpha),
        1 => Some(Team::Bravo),
        _ => None,
    }).collect();
    let local = saved.local_team.and_then(|t| match t {
        0 => Some(Team::Alpha),
        1 => Some(Team::Bravo),
        _ => None,
    });
    let weapon_holders: Vec<Option<content::LoadoutWeapon>> = saved.rows.iter().map(|r| {
        r.weapon_item.map(|item_type| content::LoadoutWeapon {
            item_type,
            modifiers: r.weapon_modifiers.clone(),
        })
    }).collect();
    let rows: Vec<ResultRow<'_>> = saved.rows.iter().enumerate().map(|(idx, r)| {
        let entity = if r.profile == local_profile {
            LOCAL_PLAYER
        } else {
            Id { low: 0x3_0000 + idx as u64, ..LOCAL_PLAYER }
        };
        let team = if r.team == 0 { Team::Alpha } else { Team::Bravo };
        let stats = Stats {
            kills: r.kills,
            deaths: r.deaths,
            assists: r.assists,
            score: r.score,
            damage: r.damage,
            damage_received: r.damage_received,
            headshot_kills: r.headshot_kills,
            healing_done: r.healing_done,
            captures: r.captures,
            objective_score: r.objective_score,
            ..Stats::default()
        };
        ResultRow {
            entity,
            profile: &r.profile,
            name: &r.name,
            team,
            stats,
            level: r.level.max(1),
            outfit: r.outfit,
            weapon: weapon_holders[idx].as_ref(),
        }
    }).collect();

    let mut needed = match_info::match_ids(mode, map);
    let match_id = saved.match_id.unwrap_or(Id::NULL);
    needed.extend([Id::NULL, match_id]);
    needed.push(super::match_roster::LITERAL_NAME);
    for row in &rows {
        needed.extend(row.items());
        needed.push(row.entity);
    }
    let mut frames = events::announce(build, ids, &needed);
    frames.extend(match_info::match_results(build, ids, &Results {
        match_id,
        mode,
        map,
        teams: &teams,
        score_limit: saved.score_limit,
        scores: saved.scores,
        winners: &winners,
        local,
        xp_before: saved.xp_before,
        xp_after: saved.xp_after,
        level_before: saved.level_before,
        level_after: saved.level_after,
        rows: &rows,
    }));
    frames
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::WeaponProgress;
    use crate::build::{season2, season3};
    use crate::wire::{Message, Reader};

    #[test]
    fn player_level_follows_battlecat_xp_curve() {
        // Level 1 -> 2 needs 4000 + 1000*1 = 5000 XP; Level 2 -> 3 needs 6000 XP (11000 total).
        assert_eq!(player_level_from_xp(0), 1);
        assert_eq!(player_level_from_xp(4999), 1);
        assert_eq!(player_level_from_xp(5000), 2);
        assert_eq!(player_level_from_xp(10999), 2);
        assert_eq!(player_level_from_xp(11000), 3);
    }

    #[test]
    fn weapon_level_follows_flat_1500_xp_curve() {
        assert_eq!(weapon_level_from_xp(0), 1);
        assert_eq!(weapon_level_from_xp(1499), 1);
        assert_eq!(weapon_level_from_xp(1500), 2);
        assert_eq!(weapon_level_from_xp(1500 * 99), 100);
    }

    #[test]
    fn weapon_xp_sync_encodes_native_fields() {
        for build in [season2(), season3()] {
            let mut ids = IdTable::default();
            let mut prog = ProgressionData::default();
            let acr = Id::from_guid("6ACD23B05EDFC45A000330FD32B42D10").unwrap();
            prog.weapons.insert(acr, WeaponProgress { xp: 4500, level: 4 });
            let frames = weapon_xp_sync(build, &mut ids, LOCAL_PLAYER, &prog);
            assert!(!frames.is_empty());
            // Last frame is weapon_xp_sync
            let mut reader = crate::wire::FrameReader::default();
            reader.push(&frames);
            let mut last = None;
            while let Some(frame) = reader.next_frame().unwrap() {
                last = Some(Message::parse(&frame).unwrap());
            }
            let msg = last.unwrap();
            assert_eq!(msg.opcode, build.events.weapon_xp_sync.unwrap());
            let mut r = Reader::new(&msg.body);
            let _entity_idx = r.uint().unwrap();
            assert_eq!(r.uint().unwrap(), 1); // 1 weapon
            let _weapon_idx = r.uint().unwrap();
            assert_eq!(r.uint().unwrap(), 4500);
            assert_eq!(f32::from_le_bytes(r.bytes(4).unwrap().try_into().unwrap()), 4.0);
        }
    }

    #[test]
    fn character_xp_sync_encodes_native_fields() {
        let build = season3();
        let mut ids = IdTable::default();
        let mut prog = ProgressionData::default();
        let cleaner = Id::from_guid("75CD3A246160DE670002FE2E1349B63B").unwrap();
        prog.character_xp.insert(cleaner, 4600);
        let frames = character_xp_sync(build, &mut ids, LOCAL_PLAYER, &prog);
        let mut reader = crate::wire::FrameReader::default();
        reader.push(&frames);
        let mut last = None;
        while let Some(frame) = reader.next_frame().unwrap() {
            last = Some(Message::parse(&frame).unwrap());
        }
        let msg = last.unwrap();
        assert_eq!(msg.opcode, 572);
        let mut r = Reader::new(&msg.body);
        let _entity_idx = r.uint().unwrap();
        assert_eq!(r.uint().unwrap(), 1);
        assert_eq!(r.uint().unwrap(), ids.index(cleaner).unwrap());
        assert_eq!(r.uint().unwrap(), 4600);
        assert_eq!(r.uint().unwrap(), 3);
        assert_eq!(r.uint().unwrap(), 0);
        assert_eq!(r.uint().unwrap(), 0);
        assert!(r.uint().is_err());
        assert!(character_xp_sync(season2(), &mut IdTable::default(), LOCAL_PLAYER, &prog).is_empty());
        assert_eq!(character_level(0), 0);
        assert_eq!(character_level(1499), 0);
        assert_eq!(character_level(1500), 1);
        assert_eq!(character_level(1500 * 100), 100);
        assert_eq!(character_level(1500 * 400), 300);
    }

    #[test]
    fn saved_match_results_announces_all_ids_and_encodes_cleanly() {
        use crate::backend::{SavedMatchResult, SavedResultRow};
        for build in [season2(), season3()] {
            let mut ids = IdTable::default();
            let saved = SavedMatchResult {
                match_id: Some(Id { high: 1, low: 2 }),
                map_key: "arena".into(),
                mode_key: "tdm".into(),
                score_limit: 100,
                capacity: 2,
                scores: [50, 30],
                winners: vec![0],
                local_team: Some(0),
                xp_before: 1000,
                xp_after: 3500,
                level_before: 1,
                level_after: 1,
                rows: vec![SavedResultRow {
                    profile: "b8b69da0-31fc-4ebb-a7e7-112eef4d9fbd".into(),
                    name: "Player1".into(),
                    team: 0,
                    level: 5,
                    kills: 10,
                    deaths: 2,
                    score: 2000,
                    ..SavedResultRow::default()
                }],
            };
            let frames = saved_match_results(build, &mut ids, "b8b69da0-31fc-4ebb-a7e7-112eef4d9fbd", &saved);
            assert!(!frames.is_empty());
            assert!(ids.index(saved.match_id.unwrap()).is_some());
        }
    }

    #[test]
    fn weapon_level_float_and_level_up_popup_encode_cleanly() {
        assert!((weapon_level_float(0) - 1.0).abs() < 1e-6);
        assert!((weapon_level_float(750) - 1.5).abs() < 1e-6);
        assert!((weapon_level_float(1500) - 2.0).abs() < 1e-6);
        let build = season3();
        let mut ids = IdTable::default();
        let weapon = Id::from_guid("6ACD23B05EDFC6A500033109DC46488C").unwrap();
        let frames = weapon_level_up(build, &mut ids, weapon, 2);
        let mut reader = crate::wire::FrameReader::default();
        reader.push(&frames);
        let mut last = None;
        while let Some(frame) = reader.next_frame().unwrap() {
            last = Some(Message::parse(&frame).unwrap());
        }
        let msg = last.unwrap();
        assert_eq!(msg.opcode, 506);
        let mut r = Reader::new(&msg.body);
        let _weapon_idx = r.uint().unwrap();
        assert_eq!(r.int().unwrap(), 2);

        let cleaner = Id::from_guid("75CD3A246160DE670002FE2E1349B63B").unwrap();
        let mut char_ids = IdTable::default();
        let char_frames = character_level_up(build, &mut char_ids, cleaner, 5);
        let mut cr = crate::wire::FrameReader::default();
        cr.push(&char_frames);
        let mut clast = None;
        while let Some(frame) = cr.next_frame().unwrap() {
            clast = Some(Message::parse(&frame).unwrap());
        }
        let cmsg = clast.unwrap();
        assert_eq!(cmsg.opcode, 505);
        let mut cbr = Reader::new(&cmsg.body);
        assert_eq!(cbr.uint().unwrap(), char_ids.index(cleaner).unwrap());
        assert_eq!(cbr.int().unwrap(), 5);
        assert!(cbr.finish().is_ok());
        assert!(character_level_up(season2(), &mut IdTable::default(), cleaner, 5).is_empty());
    }

    /// The (+56, category, opted in, group window) of each record in a challenge status message.
    fn records(frames: &[u8]) -> Vec<(i32, i32, bool, Option<(u32, u32)>)> {
        let mut reader = crate::wire::FrameReader::default();
        reader.push(frames);
        let mut last = None;
        while let Some(frame) = reader.next_frame().unwrap() { last = Some(Message::parse(&frame).unwrap()); }
        let message = last.unwrap();
        let mut r = Reader::new(&message.body);
        let records = (0..r.uint().unwrap()).map(|_| {
            for _ in 0..3 { r.uint().unwrap(); }
            r.byte().unwrap();
            r.int().unwrap();
            let difficulty = r.int().unwrap();
            r.int().unwrap();
            let category = r.int().unwrap();
            r.int().unwrap();
            r.boolean().unwrap();
            r.boolean().unwrap();
            let is_group = r.boolean().unwrap();
            let opted_in = r.boolean().unwrap();
            let window = if is_group {
                r.uint().unwrap();
                Some((r.uint().unwrap(), r.uint().unwrap()))
            } else {
                r.boolean().unwrap();
                None
            };
            (difficulty, category, opted_in, window)
        }).collect();
        r.finish().unwrap();
        records
    }

    #[test]
    fn catalog_lists_daily_and_legacy_challenges() {
        use crate::backend::{DailyChallenge, DailyDifficulty};
        let opt_in = config().legacy_challenges.iter().find(|legacy| legacy.opt_in).unwrap();
        let mut prog = ProgressionData { daily_start: 100, daily_end: 86_500, legacy_opted_in: Some(opt_in.group_uid), ..ProgressionData::default() };
        prog.daily_challenges.push(DailyChallenge { challenge_uid: Id::from_guid("1920B4A0608203F30002E31AD525A8E9").unwrap(),
            difficulty: DailyDifficulty::Medium, threshold: 6, progress: 2, completed: false });
        let catalog = records(&challenge_catalog(season3(), &mut IdTable::default(), &prog, &[]));
        let daily: Vec<_> = catalog.iter().filter(|record| record.1 == ChallengeCategory::Daily as i32).collect();
        assert_eq!(daily, [&(0, 0, false, Some((100, 86_500))), &(2, 0, false, None)]);
        let legacy = catalog.iter().filter(|record| record.1 == ChallengeCategory::Legacy as i32);
        assert_eq!(legacy.clone().count(), 2 * config().legacy_challenges.len());
        assert_eq!(legacy.filter(|record| record.2).count(), 1, "only the active group's challenge is opted in");

        let update = records(&legacy_update(season3(), &mut IdTable::default(), &prog, &[], &[opt_in.group_uid]));
        assert_eq!(update, [(opt_in.threshold as i32, ChallengeCategory::Legacy as i32, true, None)]);
    }

    #[test]
    fn kills_count_toward_their_weapon_class() {
        let m4a1 = Id::from_guid("6ACD23B05EDFC6A500033109DC46488C").unwrap();
        let kill = Kill { weapon: m4a1, melee: false, headshot: true, range: Some(40.), aiming: true, streak: 3 };
        let stats = kill_challenge_stats(&kill);
        for stat in [challenge_stat::KILLS, challenge_stat::HEADSHOT_KILLS, challenge_stat::KILL_SPREES,
            "51BA9EBC62F6B7910003B7AB746B5438", "D00ECC62634D80AF0004911A53CC9F73", "D00ECC62634D89950004910CD7410348"] {
            assert!(stats.contains(&stat), "{stat}");
        }
        let melee = kill_challenge_stats(&Kill { melee: true, range: None, streak: 1, ..kill });
        assert_eq!(melee, [challenge_stat::KILLS, challenge_stat::HEADSHOT_KILLS, challenge_stat::MELEE_KILLS]);
    }

    #[test]
    fn hipfire_weapon_unlocks_require_a_shot_without_aiming() {
        let smg = Id::from_guid("6ACD23B05EDFD209000331287BAEF969").unwrap();
        let p90_stat = "AABFB299634D719F00060FAC8D35C24B";
        assert!(config().legacy_challenges.iter().any(|challenge| challenge.stat_uid == Id::from_guid(p90_stat).unwrap()));
        let kill = Kill { weapon: smg, range: Some(4.), melee: false, headshot: false, aiming: false, streak: 1 };
        let expected = [challenge_stat::KILLS, "51BA9EBC62F6B7A20003B9C0D647BF32", "D00ECC62634E74740004910F007FB1F6"];
        assert_eq!(kill_challenge_stats(&kill), [expected.as_slice(), &[p90_stat]].concat());
        assert_eq!(kill_challenge_stats(&Kill { aiming: true, ..kill }), expected);
        assert!(!kill_challenge_stats(&Kill { range: None, ..kill }).contains(&p90_stat));
        assert!(!kill_challenge_stats(&Kill { melee: true, ..kill }).contains(&p90_stat));
    }

    #[test]
    fn challenge_status_encodes_s2_and_s3_wire_format() {
        let cleaner = Id::from_guid("75CD3A246160DE670002FE2E1349B63B").unwrap();
        let big_head_stat = Id::from_guid(BADGE_STAT_BIG_HEAD).unwrap();
        let mut prog = ProgressionData::default();
        prog.stats.insert(big_head_stat, 12);
        prog.character_xp.insert(cleaner, 1500 * 100); // level 100 -> Bronze mastery complete

        for (build, expected_opcode, expect_mastery) in [(season2(), 16u16, false), (season3(), 19u16, true)] {
            let mut ids = IdTable::default();
            let frames = challenge_catalog(build, &mut ids, &prog, &[]);
            let mut reader = crate::wire::FrameReader::default();
            reader.push(&frames);
            let mut last = None;
            while let Some(frame) = reader.next_frame().unwrap() {
                last = Some(Message::parse(&frame).unwrap());
            }
            let msg = last.unwrap();
            assert_eq!(msg.opcode, expected_opcode);

            let mut r = Reader::new(&msg.body);
            let count = r.uint().unwrap();
            assert!(count > 0);
            let mut badge_leaves = 0u32;
            let mut mastery_leaves = 0u32;
            let mut saw_big_head_t1 = false;
            let mut saw_cleaner_bronze = false;
            for _ in 0..count {
                let runtime_idx = r.uint().unwrap();
                let group_idx = r.uint().unwrap();
                let asset_idx = r.uint().unwrap();
                assert_eq!(runtime_idx, asset_idx);
                let flags = r.byte().unwrap();
                let progress = r.int().unwrap();
                let threshold = r.int().unwrap();
                let runtime_threshold = r.int().unwrap();
                assert_eq!(runtime_threshold, threshold);
                let category = r.int().unwrap();
                let completed_count = r.int().unwrap();
                assert_eq!(r.boolean().unwrap(), false);
                assert_eq!(r.boolean().unwrap(), true); // silent catalog
                let is_group = r.boolean().unwrap();
                assert_eq!(r.boolean().unwrap(), false);
                if is_group {
                    assert_eq!(r.uint().unwrap(), 0);
                    assert_eq!(r.uint().unwrap(), 0);
                    assert_eq!(r.uint().unwrap(), 0);
                } else {
                    assert_eq!(r.boolean().unwrap(), false);
                    assert_ne!(group_idx, ids.index(Id::NULL).unwrap());
                    if category == ChallengeCategory::Badge as i32 {
                        badge_leaves += 1;
                        if progress == 12 && threshold == 10 {
                            saw_big_head_t1 = true;
                            assert_eq!(flags, 5);
                            assert_eq!(completed_count, 1);
                        }
                    } else if category == ChallengeCategory::FactionMastery as i32 {
                        mastery_leaves += 1;
                        if progress == 100 && threshold == 100 {
                            saw_cleaner_bronze = true;
                            assert_eq!(flags, 5);
                            assert_eq!(completed_count, 1);
                        }
                    }
                }
            }
            assert!(r.finish().is_ok());
            assert_eq!(badge_leaves as usize, config().badges.len());
            assert!(saw_big_head_t1);
            if expect_mastery {
                assert!(mastery_leaves > 0);
                assert!(saw_cleaner_bronze);
            } else {
                assert_eq!(mastery_leaves, 0);
            }

            // Live weapon medal completion (non-silent, non-group, category 8).
            let medal = config().weapon_medals.values().next().unwrap().values().next().unwrap();
            let mut medal_ids = IdTable::default();
            let medal_frames = weapon_medal_completions(build, &mut medal_ids, &[medal]);
            let mut mr = crate::wire::FrameReader::default();
            mr.push(&medal_frames);
            let mut mlast = None;
            while let Some(frame) = mr.next_frame().unwrap() {
                mlast = Some(Message::parse(&frame).unwrap());
            }
            let mmsg = mlast.unwrap();
            assert_eq!(mmsg.opcode, expected_opcode);
            let mut br = Reader::new(&mmsg.body);
            assert_eq!(br.uint().unwrap(), 1);
            assert_eq!(br.uint().unwrap(), medal_ids.index(medal.challenge_uid).unwrap());
            assert_eq!(br.uint().unwrap(), medal_ids.index(Id::NULL).unwrap());
            assert_eq!(br.uint().unwrap(), medal_ids.index(medal.challenge_uid).unwrap());
            assert_eq!(br.byte().unwrap(), 5);
            assert_eq!(br.int().unwrap(), medal.threshold as i32);
            assert_eq!(br.int().unwrap(), medal.threshold as i32);
            assert_eq!(br.int().unwrap(), medal.threshold as i32);
            assert_eq!(br.int().unwrap(), ChallengeCategory::WeaponMedal as i32);
            assert_eq!(br.int().unwrap(), 1);
            assert_eq!(br.boolean().unwrap(), false);
            assert_eq!(br.boolean().unwrap(), false); // not silent
            assert_eq!(br.boolean().unwrap(), false); // not group
            assert_eq!(br.boolean().unwrap(), false);
            assert_eq!(br.boolean().unwrap(), false);
            assert!(br.finish().is_ok());
        }
    }

    #[test]
    fn match_badge_deltas_maps_authoritative_counters() {
        let stats = Stats {
            headshot_kills: 4,
            savior_kills: 2,
            healing_done: 350,
            escorting: 45,
            capturing_time: 15,
            contesting_time: 10,
            ..Stats::default()
        };
        let events = HashMap::from([
            (BADGE_STAT_LONG_FLIGHT, 3),
            (BADGE_STAT_ON_THE_GO, 5),
            (BADGE_STAT_POST_MORTAL, 1),
        ]);
        let deltas = match_badge_deltas(&stats, &events);
        assert_eq!(deltas.get(BADGE_STAT_BIG_HEAD), Some(&4));
        assert_eq!(deltas.get(BADGE_STAT_YOURE_WELCOME), Some(&2));
        assert_eq!(deltas.get(BADGE_STAT_BFFS), Some(&350));
        assert_eq!(deltas.get(BADGE_STAT_CAKE_WALK), Some(&70));
        assert_eq!(deltas.get(BADGE_STAT_LONG_FLIGHT), Some(&3));
        assert_eq!(deltas.get(BADGE_STAT_ON_THE_GO), Some(&5));
        assert_eq!(deltas.get(BADGE_STAT_POST_MORTAL), Some(&1));
        assert!(match_badge_deltas(&Stats::default(), &HashMap::new()).is_empty());
    }
}
