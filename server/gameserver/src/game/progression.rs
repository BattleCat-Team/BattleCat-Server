//! Player progression, weapon progression, career statistics, badges/challenges and last match results.
//! Values are loaded from `data/content/progression.json` (extracted from game assets).

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::OnceLock;

use anyhow::Context;
use serde::Deserialize;

use crate::backend::{CustomQuest, PrestigeState, ProgressionData, SavedMatchResult};
use crate::build::Build;
use crate::content::{self, WeaponGroup};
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
    pub time_played_alive_unranked: Id,
    pub faction_time_played: HashMap<String, Id>,
    pub faction_time_played_unranked: HashMap<String, Id>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProgressionConfig {
    pub player_xp: PlayerXpConfig,
    pub weapon_xp: WeaponXpConfig,
    pub character_xp: CharacterXpConfig,
    pub career_stats: CareerStatsConfig,
    pub weapon_medals: HashMap<Id, HashMap<MedalCondition, Medal>>,
    /// The match medals of `medals_pool.juice` that are earned during play, each repeatedly.
    pub medals: HashMap<ActionMedal, Medal>,
    weapon_mastery: WeaponMastery,
    pub character_mastery: HashMap<Id, CharacterMastery>,
    pub prestige: PrestigeConfig,
    badges: Vec<Badge>,
    legacy_challenges: Vec<LegacyChallenge>,
    daily_challenges: DailyChallenges,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrestigeConfig {
    pub max_level: i32,
    pub tracks: Vec<PrestigeTrack>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrestigeTrack {
    pub start_level: i32,
    pub xp_per_level: i32,
    pub tiers: Vec<PrestigeTier>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrestigeTier {
    pub level: i32,
    #[serde(default)]
    pub item_uid: Option<Id>,
    #[serde(default)]
    pub tokens: u32,
    #[serde(default)]
    pub unlock_all_gun_vault: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LegacyChallenge {
    group_uid: Id,
    challenge_uid: Id,
    stat_uid: Id,
    threshold: u32,
    opt_in: bool,
    /// One of the server's quests: counts a statistic like the groups without opt-in, but from the quest's own
    /// progress. Owning the reward does not complete it.
    #[serde(skip)]
    quest: bool,
    reward_store_uids: Vec<Id>,
}

/// A quest as the client knows it: a legacy group whose UIDs follow from the quest's number.
fn quest_challenge(quest: &CustomQuest) -> LegacyChallenge {
    let uid = |part: u8| Id::from_guid(&format!("B47C7E57C0DE00030002C5{:04X}0000{part:02X}", quest.id)).expect("32 hex digits");
    LegacyChallenge { group_uid: uid(9), challenge_uid: uid(7), stat_uid: quest.stat_uid, threshold: quest.threshold,
        opt_in: false, quest: true, reward_store_uids: Vec::new() }
}

/// The game's own legacy groups and the server's quests, which come with the player's progression.
fn legacy_challenges(progression: &ProgressionData) -> impl Iterator<Item = Cow<'static, LegacyChallenge>> {
    config().legacy_challenges.iter().map(Cow::Borrowed)
        .chain(progression.quests.iter().map(quest_challenge).map(Cow::Owned))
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
    /// Through penetrable cover ("Cover Penetrator").
    Cover,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ActionMedal {
    Assist,
    /// Each kill within `MULTIKILL_MS` of the one before it.
    Multikill,
    Killstreak,
    Block,
    Demolish,
    Objective,
    /// Healing of allies, not of oneself.
    Healing,
    FirstBlood,
    /// A kill as the last player alive in a mode with one life per round.
    LastOneStanding,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Medal {
    challenge_uid: Id,
    pub stat_uid: Id,
    pub threshold: u32,
    pub xp_reward: u32,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CharacterMastery {
    /// None for characters whose mastery the client has no statistic or challenges for.
    #[serde(default)]
    pub level_stat: Option<Id>,
    rewards: Vec<MasteryReward>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WeaponMastery {
    challenge_groups: WeaponMasteryChallenges,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WeaponMasteryChallenges {
    weapon_class_level: u32,
    requirements: HashMap<WeaponGroup, u32>,
    weapons: HashMap<Id, Vec<WeaponMasteryChallengeGroup>>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WeaponMasteryChallengeGroup {
    group_uid: Id,
    level: u32,
    level_challenge_uid: Id,
    class_challenge_uids: HashMap<WeaponGroup, Id>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MasteryReward {
    #[serde(flatten)]
    challenge: Option<MasteryChallenge>,
    level: u32,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MasteryChallenge {
    challenge_uid: Id,
    group_uid: Id,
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

/// Faction mastery XP (`myXPToCharacterLevel` in `xpsystem.rejuice`) and its top level (gold tier 3 in
/// `faction_character_mastery_levels.juice`).
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CharacterXpConfig {
    pub per_level: u32,
    pub max_level: u32,
}

/// Authored badge GameplayStatisticInstance UIDs from `bc_badge_statistics.juice`
/// mapped to authoritative match counters in the gameserver.
pub const BADGE_STAT_BIG_HEAD: &str = "7CDDB1A866FEF0560002C4CB44242739"; // Headshot kills (10/100/500)
pub const BADGE_STAT_LONG_FLIGHT: &str = "7CDDB1A867002DE00002C4CD4971D672"; // Longshot kills (10/100/500)
pub const BADGE_STAT_ON_THE_GO: &str = "7CDDB1A8670038EF0002C505970CAB8A"; // Hipfire kills (10/100/500)
pub const BADGE_STAT_POST_MORTAL: &str = "61060A696705A9FE0002C52B4AB33357"; // Afterlife kills (1/5/10)
pub const BADGE_STAT_YOURE_WELCOME: &str = "61060A696705AE100002C53544FF2FCA"; // Savior kills (10/50/100)
pub const BADGE_STAT_BFFS: &str = "61060A6966FF33810002C4F1D58D5F97"; // Healing done (500/750/1000)
pub const BADGE_STAT_CAKE_WALK: &str = "61060A696705AFD60002C54AB60C6ADC"; // Objective time seconds (300/1500/2700)

/// The badge statistics counted here and, for wins and MVPs, by the backend; `badges` counts the others.
#[cfg(test)]
pub const COUNTED_BADGE_STATS: [&str; 9] = [BADGE_STAT_BIG_HEAD, BADGE_STAT_LONG_FLIGHT, BADGE_STAT_ON_THE_GO, BADGE_STAT_POST_MORTAL,
    BADGE_STAT_YOURE_WELCOME, BADGE_STAT_BFFS, BADGE_STAT_CAKE_WALK, "61060A696705AEBF0002C53F1EE91C13", "61060A696705A6490002C505DA55E23B"];

#[cfg(test)]
pub fn badge_stats() -> impl Iterator<Item = Id> {
    config().badges.iter().map(|badge| badge.stat_uid)
}

/// Collects per-match badge GameplayStatistic deltas from authoritative match stats and
/// event-driven counters (longshot, hipfire, afterlife kills) for backend persistence.
pub fn match_badge_deltas<'a>(stats: &Stats, event_counts: impl IntoIterator<Item = (&'a &'static str, &'a u32)>) -> HashMap<String, u32> {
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
        .saturating_add(stats.capturing_time.max(stats.linear_capturing_time))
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
    /// `DamageDone_ByPlayer_SkillDamage`: damage to players with faction abilities and ultimates.
    pub const ABILITY_DAMAGE: &str = "ACEDA4C5642C4B670002BEE4C135ADE9";
    /// `DamageDone_ByPlayer_Gadget_ToPlayer`.
    pub const GADGET_DAMAGE: &str = "AAC2F696635A3BCE00049026D9252E36";
    /// Kills and damage on players under Burn, Blind, Disrupt, Shock, Lockout or a stun.
    pub const STATUS_AFFECTED_KILLS: &str = "AC21F0816357EA940002BE1687BC5EBB";
    pub const STATUS_AFFECTED_DAMAGE: &str = "61060A6966E336160002F9B6C619A300";
    /// `BC_Destruction`: any damage to hostile devices; the LMG and gadget (`Throwable`) shares have their own.
    pub const DEVICE_DAMAGE: &str = "1920B4A06081EFC40002E2CCFA613587";
    pub const LMG_DEVICE_DAMAGE: &str = "AAC2F696634E4C85000490154059F449";
    pub const GADGET_DEVICE_DAMAGE: &str = "AAC2F696635A3DC50004900D6FBC4902";
    /// `BC_DamageBlocked`: damage any shield or blocking device of the player absorbed.
    pub const DAMAGE_BLOCKED: &str = "1920B4A060748B600002E28062502FB5";
    pub const SNIPER_ONE_SHOT_KILLS: &str = "AC21F081634DA7B70002BE15F599CFED";
    /// Firearm kills within 1.5 s of drawing the primary or sidearm from the other one.
    pub const QUICK_SWITCH_KILLS: &str = "AABFB299634FCB910002BE0EB6476B98";
    /// Seconds sprinted with a pistol drawn.
    pub const SIDEARM_SPRINT_SECONDS: &str = "D00ECC62636BB32D0004913DD90E52AD";
    /// Statuses EMP grenades and flashbangs put on enemies.
    pub const DEVICE_STATUSES: &str = "AC21F081636CE7F00002BE1106806694";
    pub const HIJACKED_DEVICES: &str = "51BA9EBC638621FD0002BE1390BAAF43";
    /// Kills while Digital Ghillie Suit is active or ended at most 3 s ago.
    pub const CAMO_KILLS: &str = "51BA9EBC640636250002E9610BD8D71F";
    pub const EAGLE_VISION_KILLS: &str = "EB2E170E668DDE000002C3DC0B908D62";
    pub const INTEL_SUIT_ASSISTS: &str = "51BA9EBC638A4F1D0002BE1752CB71A8";
    pub const SHOCK_WIRE_KILLS_OR_ASSISTS: &str = "02F480B9646E18510002D56FEDA27745";
    pub const ADS_INTERCEPTIONS: &str = "02F480B9646B82780002D570503BC3D0";
    /// Spiderbot damage and statuses, and enemies Cherry Bomb put its status on.
    pub const SPIDERBOT_EFFECTS: &str = "7CDDB1A866F5746F0002C462B6C90C29";
    pub const CHERRY_BOMB_STATUSES: &str = "EB2E170E669093240002C40223287DE7";
    pub const MAG_BARRIER_BLOCKED: &str = "51BA9EBC631FA422000994EFA2AEAC54";
    pub const BIOVIDA_HEALING: &str = "02EDF8BF64AD3FC80002C04EBB22F5E3";
    pub const EL_REMEDIO_HEALING: &str = "51BA9EBC633732CD000323E02554AF5D";
    /// Kills as faction `LMB` (Fac003, enum 2).
    pub const LMB_KILLS: &str = "51BA9EBC636A6464000324B36245FC2A";
}

/// Ability items the challenge statistics name (their `skill_player_*` scripts).
pub mod skill_item {
    pub const DRONE_STRIKE: &str = "2736EF8C5DA75D6200032CAD1A5EE460";
    pub const SKILL015: &str = "2736EF8C61FC79A20002BA8DDD6A19EA";
    pub const TURRET: &str = "657B1595593EA9AC000034C46FE37752";
    pub const M79: &str = "D67852696024474E0002D00AF381C1B0";
    pub const BLITZ_SHIELD: &str = "08F4C1EE61D65F310002D0A725C42BFD";
    pub const SHOCK_WIRE: &str = "93D30865621F74B10002FA441E95E62A";
    pub const ACTIVE_CAMO: &str = "2736EF8C5DA4EE3000032CABA2AE0648";
    pub const EAGLE_VISION: &str = "D678526962E956370002E13FA9E01A0D";
    pub const INTEL_SUIT: &str = "2736EF8C61C252530003009F21A099C2";
    pub const SPIDERBOT: &str = "93D3086562B5BA440011B9FB1942B98B";
    pub const CHERRY_BOMB: &str = "271647AA62F456620002E18B7C7075F2";
    pub const MAG_BARRIER: &str = "2736EF8C5E72F0C50003224BF99271FD";
    pub const BIOVIDA: &str = "271647AA623A91630002DF77126361F6";
    pub const EL_REMEDIO: &str = "2736EF8C5E3874D00004E7BEEE0A72DB";
}

/// Whether `item` is the ability item `guid` of `skill_item`.
pub fn is_skill(item: Id, guid: &str) -> bool {
    Id::from_guid(guid).is_ok_and(|skill| skill == item)
}

/// What dealt damage, as the statistics tell firearms, faction abilities and gadgets apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DamageSource {
    Firearm(crate::content::WeaponGroup),
    Ability,
    Gadget,
    Other,
}

pub fn damage_source(item: Id) -> DamageSource {
    let content = crate::content::get();
    if let Some(group) = content.weapon_group(item) { return DamageSource::Firearm(group); }
    if content.factions.values().any(|faction| faction.ultimate == item || faction.abilities.contains(&item)) {
        return DamageSource::Ability;
    }
    // Gadgets are the loadout items with ammunition but no weapon group.
    if content.ammo(item).is_some() { DamageSource::Gadget } else { DamageSource::Other }
}

/// Each faction's "Score as <faction>" statistic (`bc_career_sub_statistics`), by `PlayerFactions` value.
pub fn faction_score_stat(faction: i32) -> Option<&'static str> {
    Some(match faction {
        0 => "AABFB29962226763000613E868538542",
        2 => "51BA9EBC63696C410006CBEBEDDD0A17",
        4 => "AABFB2996234841E0002BB5D7A1EDDFC",
        7 => "AABFB2996234841E0002BB59A4792963",
        8 => "AABFB2996234841E0002BB61525BE943",
        _ => return None,
    })
}

/// The healing statistic of a Libertad ability's area (`AgentHealed_PlayerSkillHealing`, self-healing excluded by
/// the caller): BioVida Boost or El Remedio, told apart by their status action. Medico Supremo counts toward neither.
pub fn healing_stat(status_action: Id) -> Option<&'static str> {
    let content = crate::content::get();
    [(skill_item::BIOVIDA, challenge_stat::BIOVIDA_HEALING), (skill_item::EL_REMEDIO, challenge_stat::EL_REMEDIO_HEALING)]
        .into_iter().find(|&(item, _)| Id::from_guid(item).ok()
            .and_then(|item| content.ability(item)?.mechanic?.area_heal())
            .is_some_and(|heal| heal.status_action == status_action))
        .map(|(_, stat)| stat)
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

/// The ability whose kills (and for Shock Wire, assists) a legacy challenge counts (`KillAgentOrKillAssist_WithSkill_*`).
fn skill_kill_stat(weapon: Id) -> Option<&'static str> {
    [
        (skill_item::DRONE_STRIKE, "51BA9EBC63039F60000322A7D72C13A0"),
        (skill_item::SKILL015, "51BA9EBC63039F41000322A6AD5BEBD5"),
        (skill_item::TURRET, "51BA9EBC62FE93D201EB1F14E4132DAE"),
        (skill_item::M79, "51BA9EBC62FE93ED01EBCD29EDE94A7E"),
        (skill_item::BLITZ_SHIELD, "51BA9EBC6356EEB000032423090532CD"),
        (skill_item::SHOCK_WIRE, challenge_stat::SHOCK_WIRE_KILLS_OR_ASSISTS),
    ].into_iter().find(|&(item, _)| is_skill(weapon, item)).map(|(_, stat)| stat)
}

/// How a kill happened, for its challenge statistics.
#[derive(Default)]
pub struct Kill {
    pub weapon: Id,
    pub melee: bool,
    pub headshot: bool,
    /// Shooter-to-impact distance; None for kills without a shot (burns).
    pub range: Option<f32>,
    pub aiming: bool,
    pub streak: i32,
    /// The killer's faction (`PlayerFactions`).
    pub faction: Option<i32>,
    /// The killing hit took the victim from full health.
    pub one_shot: bool,
    pub victim_affected: bool,
    pub quick_switch: bool,
    pub camo: bool,
    pub eagle_vision: bool,
}

/// The challenge statistics one kill counts toward. Longshot and point-blank use the weapon medal ranges.
pub fn kill_challenge_stats(kill: &Kill) -> Vec<&'static str> {
    let mut stats = vec![challenge_stat::KILLS];
    if kill.headshot { stats.push(challenge_stat::HEADSHOT_KILLS); }
    if kill.streak == 3 { stats.push(challenge_stat::KILL_SPREES); }
    if kill.victim_affected { stats.push(challenge_stat::STATUS_AFFECTED_KILLS); }
    if kill.camo { stats.push(challenge_stat::CAMO_KILLS); }
    if kill.eagle_vision { stats.push(challenge_stat::EAGLE_VISION_KILLS); }
    if kill.faction == Some(2) { stats.push(challenge_stat::LMB_KILLS); }
    if kill.melee {
        stats.push(challenge_stat::MELEE_KILLS);
        if damage_source(kill.weapon) == DamageSource::Ability {
            stats.extend(skill_kill_stat(kill.weapon));
        }
        return stats;
    }
    match damage_source(kill.weapon) {
        DamageSource::Firearm(group) => {
            let class = class_stats(group);
            let range = kill.range.unwrap_or(f32::NAN);
            stats.extend([
                class.kills,
                class.headshot_kills.filter(|_| kill.headshot),
                class.longshot_kills.filter(|_| range >= 30.),
                class.pointblank_kills.filter(|_| range <= 5.),
                class.hipfire_kills.filter(|_| kill.range.is_some() && !kill.aiming),
                Some(challenge_stat::SNIPER_ONE_SHOT_KILLS).filter(|_| group == crate::content::WeaponGroup::SniperRifle && kill.one_shot),
                Some(challenge_stat::QUICK_SWITCH_KILLS).filter(|_| kill.quick_switch && kill.range.is_some()),
            ].into_iter().flatten());
        }
        DamageSource::Gadget => stats.extend([challenge_stat::DEVICE_KILLS, challenge_stat::GADGET_KILLS]),
        DamageSource::Ability => stats.extend(skill_kill_stat(kill.weapon)),
        DamageSource::Other => {}
    }
    stats
}

/// The challenge statistics damage to an enemy player counts toward, with the amount each adds.
pub fn damage_challenge_stats(weapon: Id, melee: bool, victim_affected: bool, health_lost: u32) -> Vec<(&'static str, u32)> {
    let mut stats = Vec::new();
    if health_lost == 0 { return stats; }
    if victim_affected { stats.push((challenge_stat::STATUS_AFFECTED_DAMAGE, health_lost)); }
    if melee {
        if damage_source(weapon) == DamageSource::Ability {
            stats.push((challenge_stat::ABILITY_DAMAGE, health_lost));
        }
        return stats;
    }
    match damage_source(weapon) {
        DamageSource::Firearm(group) => stats.extend(class_stats(group).damage.map(|stat| (stat, health_lost))),
        DamageSource::Ability => {
            stats.push((challenge_stat::ABILITY_DAMAGE, health_lost));
            // Each tick of the Spiderbot's shock counts. Cherry Bomb deals no damage: its status counts (`combat_fields`).
            if is_skill(weapon, skill_item::SPIDERBOT) { stats.push((challenge_stat::SPIDERBOT_EFFECTS, 1)); }
        }
        DamageSource::Gadget => stats.push((challenge_stat::GADGET_DAMAGE, health_lost)),
        DamageSource::Other => {}
    }
    stats
}

/// The challenge statistics damage to a hostile device counts toward.
pub fn device_damage_stats(weapon: Id, amount: u32) -> Vec<(&'static str, u32)> {
    if amount == 0 { return Vec::new(); }
    let mut stats = vec![(challenge_stat::DEVICE_DAMAGE, amount)];
    match damage_source(weapon) {
        DamageSource::Firearm(crate::content::WeaponGroup::LightMachinegun) => stats.push((challenge_stat::LMG_DEVICE_DAMAGE, amount)),
        DamageSource::Gadget => stats.push((challenge_stat::GADGET_DEVICE_DAMAGE, amount)),
        _ => {}
    }
    stats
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

fn read(data: &Path) -> anyhow::Result<ProgressionConfig> {
    let path = data.join("content/progression.json");
    let text = std::fs::read_to_string(&path).with_context(|| format!("cannot read {}", path.display()))?;
    serde_json::from_str(&text).with_context(|| format!("invalid {}", path.display()))
}

/// Reads `content/progression.json` under `data`; the server calls this once at startup.
pub fn load(data: &Path) -> anyhow::Result<()> {
    CONFIG.set(read(data)?).map_err(|_| anyhow::anyhow!("progression is already loaded"))
}

pub fn config() -> &'static ProgressionConfig {
    #[cfg(test)]
    return CONFIG.get_or_init(|| read(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data")).unwrap());
    #[cfg(not(test))]
    CONFIG.get().expect("progression is loaded at startup")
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

/// PrestigeXP curve from `xpsystem.rejuice`: 10 tracks × 29 tiers (levels 1..=291).
pub fn prestige_level_from_xp(total_xp: i32) -> i32 {
    let cfg = &config().prestige;
    let mut remaining = total_xp.max(0);
    let mut level = 1;
    for track in &cfg.tracks {
        for _ in &track.tiers {
            if remaining < track.xp_per_level { return level; }
            remaining -= track.xp_per_level;
            level += 1;
        }
    }
    level.min(cfg.max_level)
}

/// Cumulative PrestigeXP required to reach `target_level` (1 -> 0).
pub fn prestige_xp_for_level(target_level: i32) -> i32 {
    let cfg = &config().prestige;
    let target = target_level.clamp(1, cfg.max_level);
    let mut level = 1;
    let mut total = 0i32;
    for track in &cfg.tracks {
        for _ in &track.tiers {
            if level >= target { return total; }
            total = total.saturating_add(track.xp_per_level);
            level += 1;
        }
    }
    total
}

pub fn prestige_track_for_level(level: i32) -> Option<&'static PrestigeTrack> {
    let cfg = &config().prestige;
    let normalized = level.max(1);
    if normalized >= cfg.max_level { return None; }
    cfg.tracks.iter().find(|t| normalized >= t.start_level && normalized < t.start_level + t.tiers.len() as i32)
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
    entries.push(StatEntry { stat: cs.time_played_alive_unranked, value: progression.playtime_seconds, history: Vec::new() });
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

    // Per-faction playtime. The career page shows the ranked plus the unranked time, and every match here is unranked.
    for (faction, &seconds) in &progression.faction_playtime {
        for stats in [&cs.faction_time_played, &cs.faction_time_played_unranked] {
            if let Some(&stat) = stats.get(faction) {
                entries.push(StatEntry { stat, value: seconds, history: Vec::new() });
            }
        }
    }

    // Tracked badge / challenge stats
    for (&stat, &value) in &progression.stats {
        entries.push(StatEntry { stat, value, history: Vec::new() });
    }
    if build.events.weapon_level_up.is_some() {
        for (&character, &xp) in &progression.character_xp {
            if let Some(stat) = config().character_mastery.get(&character).and_then(|mastery| mastery.level_stat) {
                entries.push(StatEntry { stat, value: character_level(xp), history: Vec::new() });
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
    let content = content::get();
    let mut weapons: Vec<(Id, u32, f32)> = progression.weapons.iter()
        .filter(|(id, _)| content.weapon_group(**id).is_some())
        .map(|(&id, w)| (id, w.xp, weapon_level_float(w.xp).max(w.level.max(1) as f32)))
        .collect();
    if weapons.is_empty() { return Vec::new(); }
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
/// through `22ea210` to `characterXp.maxLevel` in progression.json.
pub const CHARACTER_MASTERY_TIER: i32 = 3;
/// Obsidian is the final tier in `weapon_mastery_levels.juice`.
pub const WEAPON_MASTERY_TIER: i32 = 7;
/// Faction mastery level shown for a character's saved XP. The client's `Get Character Starting XP For Level`
/// (`2300050`) is `perLevel * L`; the gold tier ends at `maxLevel`.
pub fn character_level(xp: u32) -> u32 {
    let cfg = &config().character_xp;
    (xp / cfg.per_level).min(cfg.max_level)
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

/// Encodes S3 event 567 (S2 563) — full Prestige state sync (`sub_7FF72D2981A0`, handler `sub_7FF72C851690`).
pub fn prestige_sync(build: &Build, ids: &mut IdTable, state: &PrestigeState) -> Vec<u8> {
    let Some(opcode) = build.events.prestige_sync else { return Vec::new(); };
    let mut needed = Vec::with_capacity(state.locked_track_gear.len() + state.locked_vault_gear.len());
    if state.is_prestiging {
        needed.extend_from_slice(&state.locked_track_gear);
        needed.extend_from_slice(&state.locked_vault_gear);
    }
    let mut frames = events::announce(build, ids, &needed);
    let mut w = Writer::with_ids(ids);
    w.boolean(state.is_prestiging);
    w.boolean(state.can_prestige);
    w.uint(state.tokens);
    let (track, vault) = if state.is_prestiging {
        (state.locked_track_gear.as_slice(), state.locked_vault_gear.as_slice())
    } else {
        (&[][..], &[][..])
    };
    w.uint(track.len() as u32);
    for &item in track { w.id(item); }
    w.uint(vault.len() as u32);
    for &item in vault { w.id(item); }
    frames.extend(w.into_message(opcode));
    frames
}

/// Encodes S3 event 565 (S2 561) — Prestige gear unlock / Gun Vault clear (`sub_7FF72D2980C0`, handler `sub_7FF72C8513E0`).
pub fn prestige_unlock_gear(
    build: &Build,
    ids: &mut IdTable,
    item: Id,
    unlock_all_vault: bool,
    is_vault: bool,
    tokens: u32,
) -> Vec<u8> {
    let Some(opcode) = build.events.prestige_unlock_gear else { return Vec::new(); };
    let mut frames = events::announce(build, ids, &[item]);
    let mut w = Writer::with_ids(ids);
    w.id(item);
    w.boolean(unlock_all_vault);
    w.boolean(is_vault);
    w.uint(tokens);
    frames.extend(w.into_message(opcode));
    frames
}

/// Encodes S3 event 568 (S2 564) — Prestige token count update (`sub_7FF72D298110`, handler `sub_7FF72C8515F0`).
pub fn prestige_token_count(build: &Build, tokens: u32) -> Vec<u8> {
    let Some(opcode) = build.events.prestige_token_count else { return Vec::new(); };
    let mut w = Writer::default();
    w.uint(tokens);
    w.into_message(opcode)
}

#[derive(Clone, Copy)]
#[repr(i32)]
enum ChallengeCategory {
    Daily = 0,
    Medal = 2,
    Legacy = 5,
    Badge = 4,
    WeaponMastery = 7,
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
    /// Sent as a group record (+82); a group is the parent of other records.
    is_group: bool,
}

impl ChallengeStatus {
    fn new(uid: Id, group: Id, category: ChallengeCategory, progress: u32, threshold: u32, completed: bool) -> Self {
        Self { uid, group, category, progress, threshold, completed, difficulty: None, opted_in: false, window: (0, 0), is_group: false }
    }

    fn group(uid: Id, category: ChallengeCategory, completed: bool) -> Self {
        Self { is_group: true, ..Self::new(uid, Id::NULL, category, 0, 0, completed) }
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
        let is_group = status.is_group;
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
            statuses.push(ChallengeStatus::group(badge.group_uid, category, false));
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
                let Some(challenge) = &reward.challenge else { continue };
                let completed = level >= reward.level;
                statuses.push(ChallengeStatus { progress: level, threshold: reward.level, ..ChallengeStatus::group(challenge.group_uid, category, completed) });
                statuses.push(ChallengeStatus::new(challenge.challenge_uid, challenge.group_uid, category, level, reward.level, completed));
            }
        }
    }
    if build.codec == crate::build::Codec::Season3 {
        statuses.extend(weapon_mastery_statuses(progression, None));
        statuses.extend(legacy_statuses(progression, owned));
        statuses.extend(daily_statuses(progression));
    }
    challenge_status(build, ids, &statuses, true)
}

fn weapon_mastery_statuses(progression: &ProgressionData, weapon_only: Option<Id>) -> Vec<ChallengeStatus> {
    use WeaponGroup::*;
    let classes = [AssaultRifle, SubMachinegun, Shotgun, LightMachinegun, Rifle, SniperRifle, Pistol];
    let mastery = &config().weapon_mastery.challenge_groups;
    let mut class_counts = HashMap::<WeaponGroup, u32>::new();
    for (weapon, progress) in &progression.weapons {
        if progress.level >= mastery.weapon_class_level && let Some(class) = content::get().weapon_group(*weapon) {
            *class_counts.entry(class).or_default() += 1;
        }
    }

    let mut weapons: Vec<_> = mastery.weapons.iter()
        .filter(|&(&weapon, _)| weapon_only.is_none_or(|only| weapon == only)).collect();
    weapons.sort_by_key(|(weapon, _)| weapon.to_guid());
    let category = ChallengeCategory::WeaponMastery;
    let mut statuses = Vec::new();
    for (weapon, groups) in weapons {
        let level = progression.weapons.get(weapon).map_or(1, |progress| progress.level.max(1));
        for group in groups {
            let level_met = level >= group.level;
            let classes_met = group.class_challenge_uids.keys().all(|class| {
                class_counts.get(class).copied().unwrap_or(0) >= mastery.requirements[class]
            });
            statuses.push(ChallengeStatus::group(group.group_uid, category, level_met && classes_met));
            statuses.push(ChallengeStatus::new(group.level_challenge_uid, group.group_uid, category,
                level.min(group.level), group.level, level_met));
            statuses.extend(classes.iter().filter_map(|class| {
                let uid = *group.class_challenge_uids.get(class)?;
                let threshold = mastery.requirements[class];
                let count = class_counts.get(class).copied().unwrap_or(0);
                Some(ChallengeStatus::new(uid, group.group_uid, category, count.min(threshold), threshold, count >= threshold))
            }));
        }
    }
    statuses
}

pub fn weapon_mastery_update(build: &Build, ids: &mut IdTable, progression: &ProgressionData,
    weapon: Id, old_level: u32, new_level: u32) -> Vec<u8> {
    if build.codec != crate::build::Codec::Season3 { return Vec::new(); }
    let class_level = config().weapon_mastery.challenge_groups.weapon_class_level;
    let weapon_only = (!(old_level < class_level && class_level <= new_level)).then_some(weapon);
    challenge_status(build, ids, &weapon_mastery_statuses(progression, weapon_only), true)
}

/// The legacy unlock groups and custom quests: opt-in groups count earned XP while active, quests a statistic since
/// they exist, the others a lifetime statistic.
fn legacy_statuses(progression: &ProgressionData, owned: &[Id]) -> Vec<ChallengeStatus> {
    legacy_challenges(progression)
        .flat_map(|legacy| legacy_status(&legacy, progression, owned, 0)).collect()
}

fn legacy_status(legacy: &LegacyChallenge, progression: &ProgressionData, owned: &[Id], delta: u32) -> [ChallengeStatus; 2] {
    let category = ChallengeCategory::Legacy;
    let earned = if legacy.opt_in || legacy.quest { progression.legacy_progress.get(&legacy.group_uid) }
        else { progression.stats.get(&legacy.stat_uid) };
    let unlocked = !legacy.reward_store_uids.is_empty() && legacy.reward_store_uids.iter().all(|uid| owned.contains(uid));
    let progress = earned.copied().unwrap_or(0).saturating_add(delta)
        .max(if unlocked { legacy.threshold } else { 0 }).min(legacy.threshold);
    let completed = progress >= legacy.threshold;
    let mut challenge = ChallengeStatus::new(legacy.challenge_uid, legacy.group_uid, category, progress, legacy.threshold, completed);
    challenge.opted_in = progression.legacy_opted_in == Some(legacy.group_uid);
    [ChallengeStatus::group(legacy.group_uid, category, completed), challenge]
}

/// The period's daily challenges. They are sent without a parent group: the client keeps ungrouped
/// challenges in its per-category list (challenge manager +40 + 56 × category, apply `13677e0`), which
/// is what `RClient:GetPlayerDailyChallenges` returns; a challenge under a group never reaches it.
fn daily_statuses(progression: &ProgressionData) -> Vec<ChallengeStatus> {
    if progression.daily_challenges.is_empty() { return Vec::new(); }
    let category = ChallengeCategory::Daily;
    let mut group = ChallengeStatus::group(config().daily_challenges.group_uid, category, false);
    group.window = (progression.daily_start, progression.daily_end);
    let mut statuses = vec![group];
    statuses.extend(progression.daily_challenges.iter().map(|daily| {
        let mut status = ChallengeStatus::new(daily.challenge_uid, Id::NULL, category, daily.progress, daily.threshold, daily.completed);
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

/// Projects uncommitted match totals over the saved challenge snapshot, and announces the quests they complete.
pub fn live_legacy_update(build: &Build, ids: &mut IdTable, progression: &ProgressionData, owned: &[Id],
    match_stats: &HashMap<String, u32>, xp: u32, sent: &mut HashMap<Id, u32>) -> Vec<u8> {
    if build.codec != crate::build::Codec::Season3 { return Vec::new(); }
    let (mut updates, mut announced) = (Vec::new(), Vec::new());
    for legacy in legacy_challenges(progression) {
        let delta = if legacy.opt_in {
            if progression.legacy_opted_in == Some(legacy.group_uid) { xp } else { 0 }
        } else {
            match_stats.get(legacy.stat_uid.to_guid().as_str()).copied().unwrap_or(0)
        };
        let [group, challenge] = legacy_status(&legacy, progression, owned, delta);
        let previous = sent.entry(challenge.uid).or_insert_with(|| {
            legacy_status(&legacy, progression, owned, 0)[1].progress
        });
        if challenge.progress != *previous {
            *previous = challenge.progress;
            // A completed group that is not silent opens the client's challenge popup.
            if legacy.quest && challenge.completed { &mut announced } else { &mut updates }.extend([group, challenge]);
        }
    }
    let mut frames = challenge_status(build, ids, &updates, true);
    frames.extend(challenge_status(build, ids, &announced, false));
    frames
}

pub fn weapon_medal_completions(build: &Build, ids: &mut IdTable, medals: &[&Medal]) -> Vec<u8> {
    medal_completions(build, ids, medals, ChallengeCategory::WeaponMedal)
}

pub fn action_medal_completions(build: &Build, ids: &mut IdTable, medals: &[&Medal]) -> Vec<u8> {
    medal_completions(build, ids, medals, ChallengeCategory::Medal)
}

fn medal_completions(build: &Build, ids: &mut IdTable, medals: &[&Medal], category: ChallengeCategory) -> Vec<u8> {
    let statuses: Vec<_> = medals.iter().map(|medal| ChallengeStatus::new(medal.challenge_uid, Id::NULL, category, medal.threshold, medal.threshold, true)).collect();
    challenge_status(build, ids, &statuses, false)
}

/// The end-of-match medals of `medals_pool.juice` (`Medal` assets, not achievement medals) the win, draw or loss
/// banner lists: Victory or A Tie?!, High Score (best score on the team) and Complete Game.
pub mod match_medal {
    pub const WIN: &str = "1920B4A0602C16050002E252CF529D40";
    pub const DRAW: &str = "1920B4A060808BC70002E2B54F337CBA";
    /// Complete Game: the banner shows the arena or linear variant; the generic `Medal Complete` shows nothing.
    pub const COMPLETE_ARENA: &str = "61060A6966C524B40002C4BA3DB7093F";
    pub const COMPLETE_LINEAR: &str = "61060A6966C517E50002C497AA55DBB3";
    pub const HIGHEST_SCORE: &str = "1920B4A0602C170D0002E25D7B5DD8F9";
    /// Party Match Complete: a match finished in a party.
    pub const COMPLETE_PARTY: &str = "7720D95861EF047C0002BA9221D1CF4A";
}

/// The end-of-match medals a player earned: completed `Medal` challenges (category Medal), which the banner shows.
pub fn match_medals(mode: &str, won: bool, draw: bool, best_on_team: bool, party: bool) -> Vec<&'static str> {
    let mut medals = Vec::new();
    if won { medals.push(match_medal::WIN); }
    if draw { medals.push(match_medal::DRAW); }
    if best_on_team { medals.push(match_medal::HIGHEST_SCORE); }
    // Escort is the only linear (attack/defend track) mode; every other mode is an arena mode.
    medals.push(if mode == "escort" { match_medal::COMPLETE_LINEAR } else { match_medal::COMPLETE_ARENA });
    if party { medals.push(match_medal::COMPLETE_PARTY); }
    medals
}

pub fn match_medal_completions(build: &Build, ids: &mut IdTable, medals: &[&str]) -> Vec<u8> {
    let statuses: Vec<_> = medals.iter().filter_map(|guid| Id::from_guid(guid).ok())
        .map(|uid| ChallengeStatus::new(uid, Id::NULL, ChallengeCategory::Medal, 1, 1, true)).collect();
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
            faction: r.faction.unwrap_or(build.layout.faction_none),
            stats,
            level: r.level.max(1),
            prestige_level: r.prestige_level,
            is_prestiging: r.is_prestiging,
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
                    faction: None,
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

    /// The (+56, category, opted in, group window, parent group) of each record in a challenge status message.
    fn records(frames: &[u8]) -> Vec<(i32, i32, bool, Option<(u32, u32)>, u32)> {
        let mut reader = crate::wire::FrameReader::default();
        reader.push(frames);
        let mut last = None;
        while let Some(frame) = reader.next_frame().unwrap() { last = Some(Message::parse(&frame).unwrap()); }
        let message = last.unwrap();
        let mut r = Reader::new(&message.body);
        let records = (0..r.uint().unwrap()).map(|_| {
            r.uint().unwrap();
            let group = r.uint().unwrap();
            r.uint().unwrap();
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
            (difficulty, category, opted_in, window, group)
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
        // The daily challenge has no parent, like the group record itself: the client lists only ungrouped dailies.
        assert_eq!(daily, [&(0, 0, false, Some((100, 86_500)), daily[0].4), &(2, 0, false, None, daily[0].4)]);
        let legacy = catalog.iter().filter(|record| record.1 == ChallengeCategory::Legacy as i32);
        assert_eq!(legacy.clone().count(), 2 * config().legacy_challenges.len());
        assert_eq!(legacy.filter(|record| record.2).count(), 1, "only the active group's challenge is opted in");

        let update = records(&legacy_update(season3(), &mut IdTable::default(), &prog, &[], &[opt_in.group_uid]));
        assert_eq!(update.len(), 1);
        assert_eq!((update[0].0, update[0].1, update[0].2, update[0].3), (opt_in.threshold as i32, ChallengeCategory::Legacy as i32, true, None));
    }

    #[test]
    fn live_legacy_progress_combines_saved_and_match_totals_without_resending() {
        let stat_uid = "51BA9EBC63039F60000322A7D72C13A0";
        let legacy = config().legacy_challenges.iter()
            .find(|legacy| legacy.stat_uid == Id::from_guid(stat_uid).unwrap()).unwrap();
        let mut progression = ProgressionData::default();
        progression.stats.insert(legacy.stat_uid, 2);
        let mut match_stats = HashMap::from([(stat_uid.to_owned(), 3)]);
        let mut sent = HashMap::new();
        let mut ids = IdTable::default();
        let update = live_legacy_update(season3(), &mut ids, &progression, &[], &match_stats, 0, &mut sent);
        assert_eq!(sent[&legacy.challenge_uid], 5);
        assert_eq!(records(&update).len(), 2);
        assert!(live_legacy_update(season3(), &mut ids, &progression, &[], &match_stats, 0, &mut sent).is_empty());
        match_stats.insert(stat_uid.to_owned(), legacy.threshold);
        assert!(!live_legacy_update(season3(), &mut ids, &progression, &[], &match_stats, 0, &mut sent).is_empty());
        assert_eq!(sent[&legacy.challenge_uid], legacy.threshold);
        assert_eq!(progression.stats[&legacy.stat_uid], 2);
    }

    #[test]
    fn quests_count_their_own_progress_not_lifetime_statistics_or_ownership() {
        // As the backend sends them with a player's progression.
        let quests = serde_json::from_str(r#"[{"id":8,"statUid":"51BA9EBC62F6B7B40003BBDA90BACABF","threshold":25}]"#).unwrap();
        let mut progression = ProgressionData { quests, ..ProgressionData::default() };
        let quest = &quest_challenge(&progression.quests[0]);
        assert_eq!(quest.group_uid.to_guid().as_str(), "B47C7E57C0DE00030002C50008000009");
        let own = config().legacy_challenges.len();
        assert_eq!(legacy_statuses(&progression, &[]).len(), 2 * (own + 1));
        assert_eq!(legacy_statuses(&ProgressionData::default(), &[]).len(), 2 * own);
        let stat = quest.stat_uid.to_guid();
        progression.stats.insert(quest.stat_uid, quest.threshold * 10);
        let progress = |progression: &ProgressionData, delta| {
            let [group, challenge] = legacy_status(quest, progression, &quest.reward_store_uids, delta);
            assert_eq!(group.completed, challenge.completed);
            (challenge.progress, challenge.completed)
        };
        assert_eq!(progress(&progression, 0), (0, false));
        progression.legacy_progress.insert(quest.group_uid, 4);
        assert_eq!(progress(&progression, 3), (7, false));
        assert_eq!(progress(&progression, quest.threshold), (quest.threshold, true));

        let mut sent = HashMap::new();
        let update = live_legacy_update(season3(), &mut IdTable::default(), &progression, &[], &HashMap::from([(stat.as_str().to_owned(), 2)]), 0, &mut sent);
        assert!(!update.is_empty());
        assert_eq!(sent[&quest.challenge_uid], 6, "the match's own count is added to the saved progress");

        // Only the completing update is not silent, which opens the popup, and it is sent once.
        let stats = HashMap::from([(stat.as_str().to_owned(), quest.threshold)]);
        let completed = live_legacy_update(season3(), &mut IdTable::default(), &progression, &[], &stats, 0, &mut sent);
        let announced = legacy_status(quest, &progression, &[], quest.threshold);
        assert_eq!(completed, challenge_status(season3(), &mut IdTable::default(), &announced, false));
        assert_ne!(completed, challenge_status(season3(), &mut IdTable::default(), &announced, true));
        assert!(live_legacy_update(season3(), &mut IdTable::default(), &progression, &[], &stats, 0, &mut sent).is_empty());
    }

    #[test]
    fn mastery_catalog_includes_pristine_and_pyroclastic_class_progress() {
        let weapon = Id::from_guid("6ACD23B05EDFC45A000330FD32B42D10").unwrap();
        let mut progression = ProgressionData::default();
        progression.weapons.entry(weapon).or_default().level = 400;
        let statuses = weapon_mastery_statuses(&progression, Some(weapon));
        assert_eq!(statuses.len(), 11);
        assert!(!statuses[0].completed);
        assert_eq!((statuses[1].progress, statuses[1].threshold), (400, 500));
        assert_eq!((statuses[2].progress, statuses[2].threshold), (1, 4));
        assert_eq!((statuses[8].progress, statuses[8].threshold), (0, 5));
        assert!(statuses[9].completed && statuses[10].completed);
        assert_eq!((statuses[10].progress, statuses[10].threshold), (50, 50));
    }

    #[test]
    fn kills_count_toward_their_weapon_class() {
        let m4a1 = Id::from_guid("6ACD23B05EDFC6A500033109DC46488C").unwrap();
        let kill = Kill { weapon: m4a1, melee: false, headshot: true, range: Some(40.), aiming: true, streak: 3, ..Kill::default() };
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
        let kill = Kill { weapon: smg, range: Some(4.), ..Kill::default() };
        let expected = [challenge_stat::KILLS, "51BA9EBC62F6B7A20003B9C0D647BF32", "D00ECC62634E74740004910F007FB1F6"];
        assert_eq!(kill_challenge_stats(&kill), [expected.as_slice(), &[p90_stat]].concat());
        assert_eq!(kill_challenge_stats(&Kill { aiming: true, ..kill }), expected);
        assert!(!kill_challenge_stats(&Kill { range: None, ..kill }).contains(&p90_stat));
        assert!(!kill_challenge_stats(&Kill { melee: true, ..kill }).contains(&p90_stat));
    }

    #[test]
    fn ability_and_gadget_damage_feed_their_own_statistics() {
        let content = crate::content::get();
        for skill in [skill_item::TURRET, skill_item::M79, skill_item::SPIDERBOT, skill_item::CHERRY_BOMB, skill_item::BLITZ_SHIELD] {
            assert_eq!(damage_source(Id::from_guid(skill).unwrap()), DamageSource::Ability, "{skill}");
        }
        let gadget = content.factions.values().flat_map(|faction| faction.abilities.iter().copied()).next().unwrap();
        assert_eq!(damage_source(gadget), DamageSource::Ability);
        let m4a1 = Id::from_guid("6ACD23B05EDFC6A500033109DC46488C").unwrap();
        assert_eq!(damage_challenge_stats(m4a1, false, true, 40),
            [(challenge_stat::STATUS_AFFECTED_DAMAGE, 40), ("AAC2F696634D9A2B0004900DC4B7BF09", 40)]);
        let spiderbot = damage_challenge_stats(Id::from_guid(skill_item::SPIDERBOT).unwrap(), false, false, 12);
        assert_eq!(spiderbot, [(challenge_stat::ABILITY_DAMAGE, 12), (challenge_stat::SPIDERBOT_EFFECTS, 1)]);
        assert_eq!(device_damage_stats(m4a1, 30), [(challenge_stat::DEVICE_DAMAGE, 30)]);
        let turret_kill = kill_challenge_stats(&Kill { weapon: Id::from_guid(skill_item::TURRET).unwrap(), faction: Some(2), ..Kill::default() });
        assert_eq!(turret_kill, [challenge_stat::KILLS, challenge_stat::LMB_KILLS, "51BA9EBC62FE93D201EB1F14E4132DAE"]);
    }

    #[test]
    fn libertad_area_heals_are_told_apart() {
        let content = crate::content::get();
        for (item, stat) in [(skill_item::BIOVIDA, challenge_stat::BIOVIDA_HEALING), (skill_item::EL_REMEDIO, challenge_stat::EL_REMEDIO_HEALING)] {
            let heal = content.ability(Id::from_guid(item).unwrap()).and_then(|ability| ability.mechanic?.area_heal()).expect(item);
            assert_eq!(healing_stat(heal.status_action), Some(stat));
        }
        assert_eq!(healing_stat(Id::NULL), None);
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

        // Zone Control increments both capturing_time and linear_capturing_time for the same second; Cake Walk must not double-count.
        let zc = Stats { capturing_time: 20, linear_capturing_time: 20, contesting_time: 5, ..Stats::default() };
        assert_eq!(match_badge_deltas(&zc, &HashMap::new()).get(BADGE_STAT_CAKE_WALK), Some(&25));
    }

    #[test]
    fn blitz_shield_bash_counts_as_melee_and_ability_kill_and_damage() {
        let shield = Id::from_guid(skill_item::BLITZ_SHIELD).unwrap();
        let bash_kill = kill_challenge_stats(&Kill { weapon: shield, melee: true, ..Kill::default() });
        assert_eq!(bash_kill, [challenge_stat::KILLS, challenge_stat::MELEE_KILLS, "51BA9EBC6356EEB000032423090532CD"]);
        assert_eq!(damage_challenge_stats(shield, true, false, 50), [(challenge_stat::ABILITY_DAMAGE, 50)]);
        let m4a1 = Id::from_guid("6ACD23B05EDFC6A500033109DC46488C").unwrap();
        assert!(damage_challenge_stats(m4a1, true, false, 50).is_empty());
    }

    #[test]
    fn prestige_curve_and_wire_events_match_client_codecs() {
        assert_eq!(prestige_level_from_xp(0), 1);
        assert_eq!(prestige_level_from_xp(14_499), 1);
        assert_eq!(prestige_level_from_xp(14_500), 2);
        assert_eq!(prestige_xp_for_level(30), 29 * 14_500);
        assert_eq!(prestige_level_from_xp(29 * 14_500), 30);
        assert_eq!(prestige_level_from_xp(i32::MAX), 291);
        assert_eq!(config().prestige.tracks.len(), 10);

        let acr = Id::from_guid("6ACD23B05EDFC45A000330FD32B42D10").unwrap();
        let lvoa = Id::from_guid("DD5C99645E55AD1200030893AD955D49").unwrap();
        let state = PrestigeState {
            is_prestiging: true,
            can_prestige: false,
            tokens: 2,
            locked_track_gear: vec![acr],
            locked_vault_gear: vec![lvoa],
            permanent_unlocks: Vec::new(),
        };
        for build in crate::build::all() {
            let mut ids = IdTable::default();
            let frames = prestige_sync(build, &mut ids, &state);
            let mut fr = crate::wire::FrameReader::default();
            fr.push(&frames);
            let mut last = None;
            while let Some(frame) = fr.next_frame().unwrap() { last = Some(Message::parse(&frame).unwrap()); }
            let msg = last.unwrap();
            assert_eq!(msg.opcode, build.events.prestige_sync.unwrap());
            let mut r = Reader::new(&msg.body);
            assert_eq!(r.boolean().unwrap(), true);
            assert_eq!(r.boolean().unwrap(), false);
            assert_eq!(r.uint().unwrap(), 2);
            assert_eq!(r.uint().unwrap(), 1);
            assert_eq!(r.uint().unwrap(), ids.index(acr).unwrap());
            assert_eq!(r.uint().unwrap(), 1);
            assert_eq!(r.uint().unwrap(), ids.index(lvoa).unwrap());
            assert!(r.finish().is_ok());

            let unlock_frames = prestige_unlock_gear(build, &mut ids, acr, false, false, 1);
            let mut ur = crate::wire::FrameReader::default();
            ur.push(&unlock_frames);
            let mut ulast = None;
            while let Some(frame) = ur.next_frame().unwrap() { ulast = Some(Message::parse(&frame).unwrap()); }
            let umsg = ulast.unwrap();
            assert_eq!(umsg.opcode, build.events.prestige_unlock_gear.unwrap());
            let mut br = Reader::new(&umsg.body);
            assert_eq!(br.uint().unwrap(), ids.index(acr).unwrap());
            assert_eq!(br.boolean().unwrap(), false);
            assert_eq!(br.boolean().unwrap(), false);
            assert_eq!(br.uint().unwrap(), 1);
            assert!(br.finish().is_ok());
        }
    }

    #[test]
    fn weapon_xp_sync_excludes_abilities_and_gadgets() {
        let acr = Id::from_guid("6ACD23B05EDFC45A000330FD32B42D10").unwrap();
        let turret = Id::from_guid("657B1595593EA9AC000034C46FE37752").unwrap();
        let frag = Id::from_guid("5C421F5C5FCDF4600002D876115C6466").unwrap();
        let mut prog = ProgressionData::default();
        prog.weapons.insert(acr, crate::backend::WeaponProgress { xp: 1500, level: 2 });
        prog.weapons.insert(turret, crate::backend::WeaponProgress { xp: 3000, level: 3 });
        prog.weapons.insert(frag, crate::backend::WeaponProgress { xp: 1500, level: 2 });

        let build = crate::build::season3();
        let mut ids = IdTable::default();
        let frames = weapon_xp_sync(build, &mut ids, LOCAL_PLAYER, &prog);
        assert!(ids.index(acr).is_some());
        assert!(ids.index(turret).is_none());
        assert!(ids.index(frag).is_none());
        assert!(!frames.is_empty());
    }
}
