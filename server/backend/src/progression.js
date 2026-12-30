// Player progression, weapon progression, mastery unlocks, badges/challenges, career stats and
// skill rating. Values come from data/content/progression.json (extracted from game assets).
import fs from "node:fs";
import path from "node:path";
import buildPolicy from "./build-policy.cjs";
import storeItems from "./store-items.cjs";
import { computeSkillRating } from "./skill-rating.cjs";
import { loadCustomQuests } from "./custom-quests.js";

const DATA = JSON.parse(fs.readFileSync(path.join(buildPolicy.DATA_DIRECTORY, "content/progression.json"), "utf8"));
const AMMO = JSON.parse(fs.readFileSync(path.join(buildPolicy.DATA_DIRECTORY, "content/weapons/ammo.json"), "utf8"));
const UID = /^[0-9A-F]{32}$/u;
const CHARACTER_XP = DATA.characterXp;
const MASTERY_CHALLENGES = DATA.weaponMastery.challengeGroups;
/// Only real primary/secondary firearms (those with a weaponGroup in ammo.json) track weapon XP and levels.
const TRACKABLE_WEAPONS = new Set(
  Object.entries(AMMO.weapons).filter(([, weapon]) => Boolean(weapon.weaponGroup)).map(([uid]) => uid)
);
const PRESTIGE = DATA.prestige;
const PRESTIGE_REQUIRED = new Set(PRESTIGE.requiredItems);
const PRESTIGE_STARTING = new Set(PRESTIGE.startingItems);
const NEWEST_BUILD = Object.keys(storeItems.STORE_ITEMS).at(-1);
const NO_PRESTIGE = () => ({ isPrestiging: false, tokens: 0, lockedTrackGear: [], lockedVaultGear: [], permanentUnlocks: [] });
/// Owned non-starting weapons and gadgets outside RequiredItemsShared are locked in the Gun Vault during Prestige.
const PRESTIGE_VAULT_CANDIDATES = Object.entries(AMMO.weapons)
  .filter(([uid, weapon]) =>
    !PRESTIGE_REQUIRED.has(uid) && !PRESTIGE_STARTING.has(uid) &&
    (Boolean(weapon.weaponGroup) || (weapon.name.startsWith("player_weapon_gadget_") && !weapon.name.endsWith("_detonator")))
  )
  .map(([uid]) => uid);

export function isTrackableWeapon(weaponUid) {
  return TRACKABLE_WEAPONS.has(weaponUid);
}

/// PrestigeXP curve from xpsystem.rejuice: 10 tracks × 29 tiers (levels 1..291).
export function prestigeLevelFromXp(totalXp) {
  let remaining = Math.max(0, Math.trunc(totalXp));
  let level = 1;
  for (const track of PRESTIGE.tracks) {
    for (let i = 0; i < track.tiers.length; i += 1) {
      if (remaining < track.xpPerLevel) return level;
      remaining -= track.xpPerLevel;
      level += 1;
    }
  }
  return Math.min(level, PRESTIGE.maxLevel);
}

/// Cumulative PrestigeXP required to reach `targetLevel` (1 -> 0).
export function prestigeXpForLevel(targetLevel) {
  const clamped = clamp(Math.trunc(targetLevel), 1, PRESTIGE.maxLevel);
  let level = 1;
  let total = 0;
  for (const track of PRESTIGE.tracks) {
    for (let i = 0; i < track.tiers.length; i += 1) {
      if (level >= clamped) return total;
      total += track.xpPerLevel;
      level += 1;
    }
  }
  return total;
}

export function prestigeTrackForLevel(level) {
  const normalized = Math.max(1, Math.trunc(level));
  if (normalized >= PRESTIGE.maxLevel) return null;
  return PRESTIGE.tracks.find(
    (track) => normalized >= track.startLevel && normalized < track.startLevel + track.tiers.length
  ) ?? null;
}
const MATCH_BADGE_STATS = {
  "61060A696705AEBF0002C53F1EE91C13": "won", // Player Won
  "61060A696705A6490002C505DA55E23B": "mvp", // Best in Show
};

const LEGACY = new Map(DATA.legacyChallenges.map((group) => [group.groupUid, group]));
/// Quests keep their own progress next to the opt-in groups', so what a player did before a quest existed does not count.
const QUESTS = loadCustomQuests();
const DAILY = DATA.dailyChallenges;
const DIFFICULTIES = ["easy", "medium", "hard"];
const HOUR_MS = 3_600_000;
const DAY_MS = 24 * HOUR_MS;

const clamp = (value, min, max) => Math.max(min, Math.min(max, value));

/// The daily challenge period of a time: whole days since the epoch, starting at the authored UTC reset hour.
export function dailyPeriod(now) {
  return Math.floor((now - DAILY.resetHourUtc * HOUR_MS) / DAY_MS);
}

/// A daily period's first second, in Unix seconds.
const periodStart = (period) => (period * DAY_MS + DAILY.resetHourUtc * HOUR_MS) / 1000;

/// Draws a period's daily challenges: the authored count per difficulty, each a different pool entry.
export function drawDailies(random = Math.random) {
  const pool = [...DAILY.pool];
  const drawn = [];
  for (const difficulty of DIFFICULTIES) {
    for (let count = 0; count < DAILY.counts[difficulty]; count += 1) {
      const [entry] = pool.splice(Math.floor(random() * pool.length), 1);
      drawn.push({ challengeUid: entry.challengeUid, statUid: entry.statUid, difficulty,
        threshold: entry.thresholds[difficulty], progress: 0, completed: false });
    }
  }
  return drawn;
}

/// BattleCatXP curve from xpsystem.rejuice: XP to advance from `level` = base + perLevel * level.
export function playerLevelFromXp(totalXp) {
  const xp = Math.max(0, Math.trunc(totalXp));
  const { base, perLevel } = DATA.playerXp;
  let level = 1;
  let remaining = xp;
  while (true) {
    const needed = base + perLevel * level;
    if (remaining < needed) break;
    remaining -= needed;
    level += 1;
  }
  return level;
}

/// Weapon XP curve from weapon_progression.juice: flat 1500 XP per level (growth = 0).
export function weaponLevelFromXp(totalXp) {
  const xp = Math.max(0, Math.trunc(totalXp));
  const { base, growth } = DATA.weaponXp;
  if (growth === 0) return 1 + Math.floor(xp / base);
  let level = 1;
  let remaining = xp;
  while (true) {
    const needed = base + growth * (level - 1);
    if (remaining < needed) break;
    remaining -= needed;
    level += 1;
  }
  return level;
}

export { computeSkillRating };

function defaultRow() {
  return {
    xp: 0,
    level: 1,
    prestige_xp: 0,
    prestige_level: 1,
    matches_played: 0,
    wins: 0,
    losses: 0,
    kills: 0,
    deaths: 0,
    assists: 0,
    score: 0,
    damage: 0,
    playtime_seconds: 0,
    mmr: DATA.skillRating.mmrAvg,
    faction_playtime: "{}",
    stat_history: "[]",
  };
}

function safeInt(value, min = 0, max = 1_000_000_000) {
  if (!Number.isInteger(value) || value < min || value > max)
    throw new Error(`expected integer in [${min}, ${max}]`);
  return value;
}

export function createProgression(auth, inventory = null, initialXpEvents = null, rewards = null) {
  let xpEvents = {
    weapon: Boolean(initialXpEvents?.weapon),
    player: Boolean(initialXpEvents?.player),
    character: Boolean(initialXpEvents?.character),
  };

  function account(profileId) {
    const found = auth.findAccount(profileId);
    if (!found) throw new Error(`no player ${profileId}`);
    return found;
  }

  function prestigeState(profileId) {
    const saved = auth.prestigeState(profileId);
    return saved === undefined ? NO_PRESTIGE() : JSON.parse(saved);
  }

  function savePrestigeState(profileId, state) {
    auth.savePrestigeState(profileId, JSON.stringify(state));
  }

  function ownsGearItem(profileId, appBuildId, itemUid, ownedStores, byItem) {
    const storeItem = byItem.get(itemUid);
    if (!storeItem) return true; // Native default weapon with no store item entry (M4A1, MP5A2, etc.)
    if (storeItem.unreleased) return false;
    return Boolean(storeItem.default) || ownedStores.has(storeItem.store);
  }

  function ownershipContext(profileId, appBuildId) {
    // Admin commands carry no build; they judge Prestige readiness by the newest build's store.
    const buildId = appBuildId ?? NEWEST_BUILD;
    if (!Object.hasOwn(storeItems.STORE_ITEMS, buildId)) throw new Error(`unknown build ${buildId}`);
    const items = storeItems.STORE_ITEMS[buildId];
    const byItem = new Map(items.map((item) => [item.item, item]));
    const ownedStores = inventory
      ? new Set(inventory.owned(profileId, buildId).map((item) => item.store))
      : new Set(auth.inventory(profileId).map((entry) => entry.store_uid));
    return { ownedStores, byItem };
  }

  function canStartPrestige(profileId, row, state, appBuildId) {
    if (state.isPrestiging) return false;
    const level = Math.max(1, row.prestige_level);
    if (!prestigeTrackForLevel(level)) return false;
    const { ownedStores, byItem } = ownershipContext(profileId, appBuildId);
    return PRESTIGE.requiredItems.every((uid) => ownsGearItem(profileId, appBuildId, uid, ownedStores, byItem));
  }

  function advancePrestige(profileId, row, xpGained) {
    const state = prestigeState(profileId);
    const levelBefore = Math.max(1, row.prestige_level);
    const xpBefore = row.prestige_xp;
    row.prestige_level = levelBefore;
    if (!state.isPrestiging || xpGained <= 0) {
      return {
        prestigeXpBefore: xpBefore, prestigeXpAfter: xpBefore,
        prestigeLevelBefore: levelBefore, prestigeLevelAfter: levelBefore,
        unlockedItems: [], unlockedAllVault: false, tokensGained: 0, trackCompleted: false,
      };
    }
    const track = prestigeTrackForLevel(levelBefore);
    if (!track) {
      state.isPrestiging = false;
      state.lockedTrackGear = [];
      state.lockedVaultGear = [];
      savePrestigeState(profileId, state);
      return {
        prestigeXpBefore: xpBefore, prestigeXpAfter: xpBefore,
        prestigeLevelBefore: levelBefore, prestigeLevelAfter: levelBefore,
        unlockedItems: [], unlockedAllVault: false, tokensGained: 0, trackCompleted: false,
      };
    }
    const trackEndLevel = track.startLevel + track.tiers.length;
    const trackEndXp = prestigeXpForLevel(trackEndLevel);
    const xpAfter = Math.min(trackEndXp, xpBefore + xpGained);
    const levelAfter = Math.min(trackEndLevel, prestigeLevelFromXp(xpAfter));
    row.prestige_xp = xpAfter;
    row.prestige_level = levelAfter;

    const unlockedItems = [];
    let unlockedAllVault = false;
    let tokensGained = 0;
    const lockedTrack = new Set(state.lockedTrackGear);
    for (const tier of track.tiers) {
      if (tier.level < levelBefore || tier.level >= levelAfter) continue;
      if (tier.itemUid && lockedTrack.delete(tier.itemUid)) unlockedItems.push(tier.itemUid);
      if (tier.tokens) {
        state.tokens += tier.tokens;
        tokensGained += tier.tokens;
      }
      if (tier.unlockAllGunVault) {
        unlockedAllVault = true;
        lockedTrack.clear();
        state.lockedVaultGear = [];
      }
    }
    state.lockedTrackGear = [...lockedTrack];
    const trackCompleted = levelAfter >= trackEndLevel;
    if (trackCompleted) {
      state.isPrestiging = false;
      state.tokens = 0;
      state.lockedTrackGear = [];
      state.lockedVaultGear = [];
    }
    savePrestigeState(profileId, state);
    return {
      prestigeXpBefore: xpBefore, prestigeXpAfter: xpAfter,
      prestigeLevelBefore: levelBefore, prestigeLevelAfter: levelAfter,
      unlockedItems, unlockedAllVault, tokensGained, trackCompleted,
    };
  }

  /// The legacy opt-in and its XP progress, and the current period's daily challenges (drawn and
  /// saved when the period changed).
  function challengeState(profileId, now = Date.now()) {
    const saved = JSON.parse(auth.challengeState(profileId) ?? "{}");
    const state = {
      legacy: { optedIn: saved.legacy?.optedIn ?? null, progress: saved.legacy?.progress ?? {},
        rewardedQuests: saved.legacy?.rewardedQuests ?? [] },
      daily: saved.daily,
    };
    const period = dailyPeriod(now);
    if (state.daily?.period !== period) {
      state.daily = { period, challenges: drawDailies() };
      saveChallengeState(profileId, state);
    }
    return state;
  }

  function saveChallengeState(profileId, state) {
    auth.saveChallengeState(profileId, JSON.stringify(state));
  }

  /// Advances the opted-in legacy group by earned XP, and the custom quests and daily challenges by statistic
  /// deltas. Returns the daily XP reward and the store items of completed legacy groups and quests.
  function advanceChallenges(profileId, xpGained, statDeltas) {
    const state = challengeState(profileId);
    const unlocked = [];
    const group = LEGACY.get(state.legacy.optedIn);
    if (group && xpGained > 0) {
      const progress = Math.min(group.threshold, (state.legacy.progress[group.groupUid] ?? 0) + xpGained);
      state.legacy.progress[group.groupUid] = progress;
      if (progress >= group.threshold) {
        unlocked.push(...group.rewardStoreUids);
        state.legacy.optedIn = null;
      }
    }
    for (const { groupUid, statUid, threshold, rewardStoreUids } of QUESTS) {
      const { progress, rewardedQuests } = state.legacy;
      const delta = statDeltas.get(statUid) ?? 0;
      if (delta > 0) progress[groupUid] = Math.min(threshold, (progress[groupUid] ?? 0) + delta);
      // Not only on reaching it: a host can lower the threshold below a player's progress.
      if ((progress[groupUid] ?? 0) < threshold || rewardedQuests.includes(groupUid)) continue;
      rewardedQuests.push(groupUid);
      unlocked.push(...rewardStoreUids);
    }
    let xpReward = 0;
    for (const daily of state.daily.challenges) {
      const delta = statDeltas.get(daily.statUid) ?? 0;
      if (daily.completed || delta <= 0) continue;
      daily.progress = Math.min(daily.threshold, daily.progress + delta);
      if (daily.progress >= daily.threshold) {
        daily.completed = true;
        xpReward += DAILY.xpRewards[daily.difficulty];
      }
    }
    saveChallengeState(profileId, state);
    if (unlocked.length) auth.grantItems(profileId, unlocked);
    return { xpReward, unlocked };
  }

  /// Revokes the legacy challenge and quest rewards the player has not earned, so those items stay locked
  /// until their challenge is done. Returns the revoked store UIDs.
  function relockChallenges(profileId) {
    const { legacy } = challengeState(profileId);
    const stats = new Map(auth.playerStats(profileId).map(({ stat_uid, value }) => [stat_uid, value]));
    const earned = (group) => (group.optIn || group.quest ? legacy.progress[group.groupUid] ?? 0 : stats.get(group.statUid) ?? 0) >= group.threshold;
    const groups = [...DATA.legacyChallenges, ...QUESTS];
    const kept = new Set([...groups.filter(earned).flatMap(({ rewardStoreUids }) => rewardStoreUids),
      ...(rewards?.granted(profileId) ?? [])]);
    const locked = [...new Set(groups.flatMap(({ rewardStoreUids }) => rewardStoreUids))]
      .filter((uid) => !kept.has(uid));
    auth.revokeItems(profileId, locked);
    return locked;
  }

  function loadRow(profileId) {
    return auth.progression(profileId) ?? defaultRow();
  }

  /// Adds a match's combat totals and playtime to the career row and returns the validated values.
  function addCareerTotals(row, input) {
    const totals = {
      kills: safeInt(input.kills, 0, 10_000), deaths: safeInt(input.deaths, 0, 10_000), assists: safeInt(input.assists, 0, 10_000),
      score: safeInt(input.score, 0, 10_000_000), damage: safeInt(input.damage, 0, 100_000_000),
      playtime_seconds: safeInt(input.playtimeSeconds, 0, 86_400),
    };
    for (const [key, value] of Object.entries(totals)) row[key] += value;
    const factionPlaytime = JSON.parse(row.faction_playtime || "{}");
    for (const [faction, seconds] of Object.entries(input.factionPlaytime ?? {}))
      if (/^\d+$/u.test(faction)) factionPlaytime[faction] = (factionPlaytime[faction] ?? 0) + safeInt(seconds, 0, 86_400);
    row.faction_playtime = JSON.stringify(factionPlaytime);
    return totals;
  }

  /// The career page's averages over every recorded match.
  function careerAverages(row) {
    if (row.playtime_seconds === 0) return { spm: 0, dpm: 0, kdr: 0, wlr: 0, skillRating: 0 };
    const minutes = Math.max(row.playtime_seconds / 60, 1 / 60);
    const spm = row.score / minutes;
    const dpm = row.damage / minutes;
    const kdr = row.kills / Math.max(row.deaths, 1);
    const wlr = row.wins / Math.max(row.losses, 1);
    return { spm, dpm, kdr, wlr, skillRating: computeSkillRating({ spm, kdr, mmr: row.mmr, dpm }) };
  }

  /// One history entry. The client shows the newest entry as the current value and compares it with the ones before.
  function historyEntry({ spm, dpm, kdr, wlr, skillRating }) {
    return {
      wlr: Math.round(wlr * 100), kdr: Math.round(kdr * 100), spm: Math.round(spm * 100), dpm: Math.round(dpm * 100),
      mmr: skillRating,
    };
  }

  function snapshot(profileId, appBuildId) {
    const row = loadRow(profileId);
    const factionPlaytime = JSON.parse(row.faction_playtime || "{}");
    const { spm, dpm, kdr, wlr, skillRating } = careerAverages(row);
    const statHistory = JSON.parse(row.stat_history || "[]");
    // Older entries hold single matches; the newest one is what the page shows.
    if (statHistory.length) statHistory[statHistory.length - 1] = historyEntry({ spm, dpm, kdr, wlr, skillRating });
    const weaponProgressions = auth.weaponProgressions(profileId);
    unlockChallengeSkins(profileId, weaponProgressions);
    const weapons = Object.fromEntries(
      weaponProgressions
        .filter(({ weapon_uid }) => TRACKABLE_WEAPONS.has(weapon_uid))
        .map(({ weapon_uid, xp, level }) => [weapon_uid, { xp, level }])
    );
    const stats = Object.fromEntries(
      auth.playerStats(profileId).map(({ stat_uid, value }) => [stat_uid, value])
    );
    const characterXp = {};
    for (const id of Object.keys(DATA.characterMastery)) {
      if (Object.hasOwn(stats, id)) {
        characterXp[id] = stats[id];
        delete stats[id];
      }
    }
    const lastMatch = auth.lastMatchResult(profileId);
    const challenges = challengeState(profileId);
    const pState = prestigeState(profileId);
    const prestigeLevel = Math.max(1, row.prestige_level);
    const canPrestige = canStartPrestige(profileId, { ...row, prestige_level: prestigeLevel }, pState, appBuildId);
    return {
      xp: row.xp,
      level: row.level,
      prestigeXp: row.prestige_xp,
      prestigeLevel,
      prestige: {
        isPrestiging: pState.isPrestiging,
        canPrestige,
        tokens: pState.tokens,
        lockedTrackGear: pState.isPrestiging ? pState.lockedTrackGear : [],
        lockedVaultGear: pState.isPrestiging ? pState.lockedVaultGear : [],
        permanentUnlocks: pState.permanentUnlocks,
      },
      matchesPlayed: row.matches_played,
      wins: row.wins,
      losses: row.losses,
      kills: row.kills,
      deaths: row.deaths,
      assists: row.assists,
      score: row.score,
      damage: row.damage,
      playtimeSeconds: row.playtime_seconds,
      mmr: row.mmr,
      skillRating,
      wlr,
      kdr,
      spm,
      dpm,
      factionPlaytime,
      statHistory,
      weapons,
      stats,
      characterXp,
      legacyOptedIn: challenges.legacy.optedIn,
      legacyProgress: challenges.legacy.progress,
      // Every game server gets them from here, also on another machine, so only this server needs the quest file.
      quests: QUESTS.map(({ id, statUid, threshold }) => ({ id, statUid, threshold })),
      dailyChallenges: challenges.daily.challenges.map(({ statUid, ...daily }) => daily),
      dailyStart: periodStart(challenges.daily.period),
      dailyEnd: periodStart(challenges.daily.period + 1),
      lastMatchResult: lastMatch ? JSON.parse(lastMatch.result_json) : null,
    };
  }

  function unlockMasterySkins(profileId, weaponUid, newLevel) {
    const rewards = DATA.weaponMastery.weapons[weaponUid];
    if (!rewards) return [];
    const unlocked = rewards.filter((entry) => newLevel >= entry.weaponLevel).map((entry) => entry.storeUid);
    if (unlocked.length) auth.grantItems(profileId, unlocked);
    return unlocked;
  }

  function unlockChallengeSkins(profileId, progressions) {
    const levels = new Map(progressions.map(({ weapon_uid, level }) => [weapon_uid, level]));
    const classCounts = new Map();
    for (const [weapon, level] of levels) {
      const group = AMMO.weapons[weapon]?.weaponGroup;
      if (group && level >= MASTERY_CHALLENGES.weaponClassLevel) {
        classCounts.set(group, (classCounts.get(group) ?? 0) + 1);
      }
    }
    const earned = [];
    for (const [weapon, level] of levels) {
      for (const challenge of MASTERY_CHALLENGES.weapons[weapon] ?? []) {
        if (level >= challenge.level && Object.keys(challenge.classChallengeUids).every((group) =>
          (classCounts.get(group) ?? 0) >= MASTERY_CHALLENGES.requirements[group])) {
          earned.push(challenge.storeUid);
        }
      }
    }
    if (!earned.length) return [];
    const owned = new Set(auth.inventory(profileId).map(({ store_uid }) => store_uid));
    const unlocked = earned.filter((uid) => !owned.has(uid));
    if (unlocked.length) auth.grantItems(profileId, unlocked);
    return unlocked;
  }

  /// The valid statistic counts of a match as [UID, amount]; character mastery XP has its own field.
  function readStatDeltas(deltas) {
    return Object.entries(deltas)
      .filter(([uid]) => UID.test(uid) && !Object.hasOwn(DATA.characterMastery, uid))
      .map(([uid, delta]) => [uid, safeInt(delta, 0, 1_000_000)]);
  }

  function characterMasteryRewards(character, beforeXp, afterXp) {
    const before = Math.min(Math.floor(beforeXp / CHARACTER_XP.perLevel), CHARACTER_XP.maxLevel);
    const after = Math.min(Math.floor(afterXp / CHARACTER_XP.perLevel), CHARACTER_XP.maxLevel);
    return DATA.characterMastery[character].rewards
      .filter(({ level }) => before < level && level <= after)
      .map(({ storeUid }) => storeUid);
  }

  function evaluateBadges(profileId, statsMap, match) {
    const before = new Map(statsMap);
    const changedStats = new Map();
    const bump = (statUid, amount) => {
      if (amount <= 0) return;
      const next = (statsMap.get(statUid) ?? 0) + amount;
      statsMap.set(statUid, next);
      changedStats.set(statUid, next);
    };
    for (const [stat, metric] of Object.entries(MATCH_BADGE_STATS)) {
      if (match[metric]) bump(stat, 1);
    }
    for (const [uid, delta] of match.statDeltas) bump(uid, delta);
    // These keep the best match rather than a total.
    for (const [uid, value] of match.statBests) bump(uid, value - (statsMap.get(uid) ?? 0));
    const crossed = ({ statUid, threshold }) =>
      (before.get(statUid) ?? 0) < threshold && (statsMap.get(statUid) ?? 0) >= threshold;
    const newlyUnlocked = DATA.badges.filter(crossed).map(({ rewardStoreUid }) => rewardStoreUid);
    // Legacy groups without opt-in progress through the player's lifetime statistics.
    for (const group of DATA.legacyChallenges) {
      if (!group.optIn && crossed(group)) newlyUnlocked.push(...group.rewardStoreUids);
    }
    for (const [character, amount] of match.characterXp) {
      bump(character, amount);
      newlyUnlocked.push(...characterMasteryRewards(character, before.get(character) ?? 0, statsMap.get(character) ?? 0));
    }

    if (changedStats.size) auth.savePlayerStats(profileId, [...changedStats.entries()]);
    if (newlyUnlocked.length) auth.grantItems(profileId, [...new Set(newlyUnlocked)]);
    return [...new Set(newlyUnlocked)];
  }

  return Object.freeze({
    getXpEvents() {
      return { ...xpEvents };
    },

    setXpEvents({ weapon, player, character }) {
      xpEvents = {
        weapon: Boolean(weapon),
        player: Boolean(player),
        character: Boolean(character),
      };
      return { ...xpEvents };
    },

    get(profileId, appBuildId) {
      const id = account(profileId).id;
      return snapshot(id, appBuildId);
    },

    grantXp(profileId, amountText) {
      const id = account(profileId).id;
      const amount = safeInt(Number(amountText), 1, 100_000_000);
      const row = loadRow(id);
      const xpBefore = row.xp;
      const levelBefore = row.level;
      row.xp += amount;
      row.level = playerLevelFromXp(row.xp);
      const prestigeDelta = advancePrestige(id, row, amount);
      auth.saveProgression(id, row);
      const { unlocked } = advanceChallenges(id, amount, new Map());
      unlocked.push(...(rewards?.earn(id, { playerXp: amount }).unlocked ?? []));
      return { xpBefore, levelBefore, xpAfter: row.xp, levelAfter: row.level, unlocked, prestigeDelta };
    },

    /// Starts the player's next Prestige track, locking non-starting weapons and gadgets.
    startPrestige(profileId, appBuildId) {
      const id = account(profileId).id;
      const row = loadRow(id);
      const level = Math.max(1, row.prestige_level);
      const state = prestigeState(id);
      if (state.isPrestiging) throw new Error("already prestiging");
      const track = prestigeTrackForLevel(level);
      if (!track) throw new Error("all prestige tracks are complete");
      const { ownedStores, byItem } = ownershipContext(id, appBuildId);
      const missing = PRESTIGE.requiredItems.find((uid) => !ownsGearItem(id, appBuildId, uid, ownedStores, byItem));
      if (missing) throw new Error(`missing required item ${missing} to prestige`);

      const lockedTrackGear = track.tiers
        .map((tier) => tier.itemUid)
        .filter((uid) => uid && !PRESTIGE_STARTING.has(uid));
      const lockedVaultGear = PRESTIGE_VAULT_CANDIDATES
        .filter((uid) => ownsGearItem(id, appBuildId, uid, ownedStores, byItem));

      state.isPrestiging = true;
      state.tokens = 0;
      state.lockedTrackGear = lockedTrackGear;
      state.lockedVaultGear = lockedVaultGear;
      row.prestige_level = level;
      savePrestigeState(id, state);
      auth.saveProgression(id, row);
      return snapshot(id, appBuildId);
    },

    /// Spends one Prestige Token to unlock a currently prestige-locked weapon or gadget for this track.
    unlockPrestigeGear(profileId, itemUid) {
      const id = account(profileId).id;
      if (!UID.test(itemUid)) throw new Error("item UID must be 32 uppercase hex digits");
      const state = prestigeState(id);
      if (!state.isPrestiging) throw new Error("not currently prestiging");
      if (state.tokens <= 0) throw new Error("no prestige tokens available");
      const inTrack = state.lockedTrackGear.indexOf(itemUid);
      const inVault = state.lockedVaultGear.indexOf(itemUid);
      if (inTrack === -1 && inVault === -1) throw new Error(`${itemUid} is not locked by prestige`);
      const isVault = inTrack === -1;
      if (isVault) state.lockedVaultGear.splice(inVault, 1);
      else state.lockedTrackGear.splice(inTrack, 1);
      state.tokens -= 1;
      savePrestigeState(id, state);
      return { itemUid, isVault, unlockAllVault: false, tokens: state.tokens, prestige: snapshot(id).prestige };
    },

    /// Admin helper: grants PrestigeXP directly while prestiging.
    grantPrestigeXp(profileId, amountText) {
      const id = account(profileId).id;
      const amount = safeInt(Number(amountText), 1, 100_000_000);
      const row = loadRow(id);
      const state = prestigeState(id);
      if (!state.isPrestiging) throw new Error("not currently prestiging");
      const delta = advancePrestige(id, row, amount);
      auth.saveProgression(id, row);
      return { ...delta, progression: snapshot(id) };
    },

    /// Makes `groupUid` the player's active legacy challenge group, or none; returns the snapshot.
    legacyOptIn(profileId, groupUid) {
      const id = account(profileId).id;
      const group = groupUid === "none" ? null : LEGACY.get(groupUid);
      if (groupUid !== "none" && !group?.optIn) throw new Error(`${groupUid} is no opt-in legacy challenge group`);
      const state = challengeState(id);
      if (group && (state.legacy.progress[group.groupUid] ?? 0) >= group.threshold) throw new Error(`${groupUid} is complete`);
      state.legacy.optedIn = group?.groupUid ?? null;
      saveChallengeState(id, state);
      return snapshot(id);
    },

    relockChallenges(profileId) {
      return { revoked: relockChallenges(account(profileId).id) };
    },

    grantWeaponXp(profileId, weaponUid, amountText) {
      const id = account(profileId).id;
      if (!UID.test(weaponUid)) throw new Error("weapon UID must be 32 uppercase hex digits");
      if (!TRACKABLE_WEAPONS.has(weaponUid)) throw new Error(`${weaponUid} does not track weapon levels`);
      const amount = safeInt(Number(amountText), 1, 100_000_000);
      const existing = auth.weaponProgressions(id).find((w) => w.weapon_uid === weaponUid);
      const xpBefore = existing?.xp ?? 0;
      const levelBefore = existing?.level ?? 1;
      const xpAfter = xpBefore + amount;
      const levelAfter = weaponLevelFromXp(xpAfter);
      auth.saveWeaponProgressions(id, [{ weapon_uid: weaponUid, xp: xpAfter, level: levelAfter }]);
      const unlocked = unlockMasterySkins(id, weaponUid, levelAfter);
      unlocked.push(...unlockChallengeSkins(id, auth.weaponProgressions(id)));
      return { weaponUid, xpBefore, levelBefore, xpAfter, levelAfter, unlocked };
    },

    grantCharacterXp(profileId, character, amountText) {
      const id = account(profileId).id;
      if (!Object.hasOwn(DATA.characterMastery, character)) throw new Error("unknown mastery character");
      const amount = safeInt(Number(amountText), 1, 1_000_000);
      const before = auth.playerStats(id).find(({ stat_uid }) => stat_uid === character)?.value ?? 0;
      const after = before + amount;
      auth.savePlayerStats(id, [[character, after]]);
      const unlocked = characterMasteryRewards(character, before, after);
      if (unlocked.length) auth.grantItems(id, unlocked);
      return { character, xpBefore: before, xpAfter: after, unlocked };
    },

    /// A match the player left before its end: its totals and challenge statistics count, the match itself does not.
    recordLeave(profileId, json) {
      const id = account(profileId).id;
      const input = JSON.parse(json);
      const statDeltas = readStatDeltas(input.statDeltas ?? {});
      const row = loadRow(id);
      addCareerTotals(row, input);
      const { xpReward } = advanceChallenges(id, 0, new Map(statDeltas));
      if (xpReward > 0) {
        row.xp += xpReward;
        row.level = playerLevelFromXp(row.xp);
        advancePrestige(id, row, xpReward);
        rewards?.earn(id, { dailyXp: xpReward });
      }
      auth.saveProgression(id, row);
      const statsMap = new Map(auth.playerStats(id).map(({ stat_uid, value }) => [stat_uid, value]));
      evaluateBadges(id, statsMap, { won: false, mvp: false, statDeltas, statBests: readStatDeltas(input.statBests ?? {}), characterXp: [] });
    },

    recordMatch(profileId, json) {
      const id = account(profileId).id;
      let input;
      try { input = JSON.parse(json); } catch { throw new Error("match-complete expects JSON"); }
      const record = (value) => value !== null && typeof value === "object" && !Array.isArray(value);
      if (!record(input) || ![input.statDeltas, input.characterXp, input.factionPlaytime, input.weaponXp, input.lastMatchResult].every(record))
        throw new Error("invalid match payload");

      const playerMult = xpEvents.player ? 2 : 1;
      const weaponMult = xpEvents.weapon ? 2 : 1;
      const characterMult = xpEvents.character ? 2 : 1;
      const xpGained = safeInt(input.xpGained, 0, 1_000_000) * playerMult;
      const won = Boolean(input.won);
      const lost = Boolean(input.lost);
      const mvp = Boolean(input.mvp);
      const statDeltas = readStatDeltas(input.statDeltas);
      const characterXp = Object.entries(input.characterXp)
        .filter(([uid]) => Object.hasOwn(DATA.characterMastery, uid))
        .map(([uid, delta]) => [uid, safeInt(delta, 0, 1_000_000) * characterMult]);

      const row = loadRow(id);
      const xpBefore = row.xp;
      const levelBefore = row.level;
      const challenges = advanceChallenges(id, xpGained, new Map(statDeltas));

      // Update player XP & level; completed daily challenges add their reward.
      const totalXpDelta = xpGained + challenges.xpReward;
      row.xp += totalXpDelta;
      row.level = playerLevelFromXp(row.xp);
      const prestigeDelta = advancePrestige(id, row, totalXpDelta);
      row.matches_played += 1;
      if (won) row.wins += 1;
      else if (lost) row.losses += 1;
      const { kills, deaths, score, damage, playtime_seconds: playtimeSeconds } = addCareerTotals(row, input);

      // Per-match metrics & MMR adjustment (clamped [0, mmrCap])
      const matchMinutes = Math.max(playtimeSeconds / 60, 1 / 60);
      const matchSpm = score / matchMinutes;
      const matchKdr = kills / Math.max(deaths, 1);
      const performanceDelta = (won ? 1.5 : lost ? -1.0 : 0.25)
        + clamp((matchKdr - 1.0) * 0.75, -1.5, 2.0)
        + clamp((matchSpm - DATA.skillRating.spmAvg) / 350, -1.0, 1.5);
      row.mmr = clamp(row.mmr + performanceDelta, 0, DATA.skillRating.mmrCap);
      const matchSkillRating = computeSkillRating({
        spm: matchSpm, kdr: matchKdr, mmr: row.mmr, dpm: damage / matchMinutes,
      });

      const history = JSON.parse(row.stat_history || "[]");
      history.push(historyEntry(careerAverages(row)));
      const limit = DATA.skillRating.historyLimit ?? 50;
      if (history.length > limit) history.splice(0, history.length - limit);
      row.stat_history = JSON.stringify(history);

      auth.saveProgression(id, row);

      // Update weapon XP & check mastery skin unlocks
      const existingWeapons = new Map(auth.weaponProgressions(id).map((w) => [w.weapon_uid, w]));
      const weaponUpdates = [];
      const newlyUnlocked = [...challenges.unlocked];
      const toSave = [];
      for (const [weaponUid, delta] of Object.entries(input.weaponXp)) {
        if (!UID.test(weaponUid) || !TRACKABLE_WEAPONS.has(weaponUid)) continue;
        const gained = safeInt(delta, 0, 1_000_000) * weaponMult;
        if (gained === 0) continue;
        const prev = existingWeapons.get(weaponUid);
        const wXpBefore = prev?.xp ?? 0;
        const wLevelBefore = prev?.level ?? 1;
        const wXpAfter = wXpBefore + gained;
        const wLevelAfter = weaponLevelFromXp(wXpAfter);
        toSave.push({ weapon_uid: weaponUid, xp: wXpAfter, level: wLevelAfter });
        weaponUpdates.push({ weaponUid, xpBefore: wXpBefore, levelBefore: wLevelBefore, xpAfter: wXpAfter, levelAfter: wLevelAfter });
        newlyUnlocked.push(...unlockMasterySkins(id, weaponUid, wLevelAfter));
      }
      if (toSave.length) {
        auth.saveWeaponProgressions(id, toSave);
        newlyUnlocked.push(...unlockChallengeSkins(id, auth.weaponProgressions(id)));
      }

      const statsMap = new Map(auth.playerStats(id).map(({ stat_uid, value }) => [stat_uid, value]));
      const unlockedBadges = evaluateBadges(id, statsMap, {
        won, mvp, statDeltas, statBests: readStatDeltas(input.statBests ?? {}), characterXp,
      });
      newlyUnlocked.push(...unlockedBadges);
      const track = rewards?.earn(id, { playerXp: xpGained, dailyXp: challenges.xpReward, matches: 1, wins: won ? 1 : 0 });
      newlyUnlocked.push(...(track?.unlocked ?? []));

      auth.saveLastMatchResult(id, JSON.stringify(input.lastMatchResult));

      return {
        xpBefore,
        levelBefore,
        xpAfter: row.xp,
        levelAfter: row.level,
        prestigeDelta,
        matchSkillRating,
        dailyXp: challenges.xpReward,
        ...(track && { rewardsTrack: { xpGained: track.xpGained, tiers: track.tiers } }),
        xpEvents: { ...xpEvents },
        weaponUpdates,
        newlyUnlocked: [...new Set(newlyUnlocked)],
        progression: snapshot(id),
      };
    },
    reset(profileId, spec = "all") {
      const id = account(profileId).id;
      const raw = String(spec ?? "all").trim();
      const [scope, weaponArg] = raw.includes(":") ? raw.split(":", 2) : [raw, null];
      switch (scope) {
        case "all":
          rewards?.reset(id);
          auth.deleteProgression(id);
          relockChallenges(id);
          break;
        case "challenges":
          auth.saveChallengeState(id, "{}");
          relockChallenges(id);
          break;
        case "prestige": {
          const row = loadRow(id);
          row.prestige_xp = 0;
          row.prestige_level = 1;
          auth.saveProgression(id, row);
          savePrestigeState(id, NO_PRESTIGE());
          break;
        }
        case "player": {
          const row = loadRow(id);
          row.xp = 0;
          row.level = 1;
          row.prestige_xp = 0;
          row.prestige_level = 1;
          auth.saveProgression(id, row);
          savePrestigeState(id, NO_PRESTIGE());
          break;
        }
        case "weapons": {
          if (weaponArg) {
            const uid = weaponArg.toUpperCase();
            if (!UID.test(uid)) throw new Error("Expected a 32-character hex weapon UID");
            auth.deleteWeaponProgression(id, uid);
          } else {
            auth.deleteWeaponProgression(id);
          }
          break;
        }
        case "badges": {
          const mastery = auth.playerStats(id).filter(({ stat_uid }) => Object.hasOwn(DATA.characterMastery, stat_uid));
          auth.deletePlayerStats(id);
          auth.savePlayerStats(id, mastery.map(({ stat_uid, value }) => [stat_uid, value]));
          relockChallenges(id);
          break;
        }
        case "stats": {
          const row = loadRow(id);
          Object.assign(row, {
            matches_played: 0, wins: 0, losses: 0, kills: 0, deaths: 0,
            assists: 0, score: 0, damage: 0, playtime_seconds: 0,
            mmr: DATA.skillRating.mmrAvg, faction_playtime: "{}", stat_history: "[]",
          });
          auth.saveProgression(id, row);
          break;
        }
        case "rewards":
          rewards?.reset(id);
          break;
        case "last_match":
          auth.deleteLastMatchResult(id);
          break;
        default:
          throw new Error(`Unknown reset scope ${JSON.stringify(scope)}; expected all, player, prestige, weapons, weapons:<uid>, badges, challenges, stats, rewards, or last_match`);
      }
      return snapshot(id);
    },
  });
}
