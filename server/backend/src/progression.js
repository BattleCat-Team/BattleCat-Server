// Player progression, weapon progression, mastery unlocks, badges/challenges, career stats and
// skill rating. Values come from data/content/progression.json (extracted from game assets).
import fs from "node:fs";
import path from "node:path";
import buildPolicy from "./build-policy.cjs";

const DATA = JSON.parse(fs.readFileSync(path.join(buildPolicy.DATA_DIRECTORY, "content/progression.json"), "utf8"));
const UID = /^[0-9A-F]{32}$/u;
const CHARACTER_XP_PER_LEVEL = 1500;
const MATCH_BADGE_STATS = {
  "61060A696705AEBF0002C53F1EE91C13": "won", // Player Won
  "61060A696705A6490002C505DA55E23B": "mvp", // Best in Show
};

const LEGACY = new Map(DATA.legacyChallenges.map((group) => [group.groupUid, group]));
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

/// Exact XDSkillRating formula from skill_rating_dictionary.mdict.
export function computeSkillRating({ spm, kdr, mmr, dpm }) {
  const s = DATA.skillRating;
  const spmScore = (clamp(spm, 0, s.spmCap) / s.spmAvg) * s.spmWeight;
  const kdrScore = (clamp(kdr, 0, s.kdrCap) / s.kdrAvg) * s.kdrWeight;
  const mmrScore = (clamp(mmr, 0, s.mmrCap) / s.mmrAvg) * s.mmrWeight;
  const dpmScore = (clamp(dpm, 0, s.dpmCap) / s.dpmAvg) * s.dpmWeight;
  return Math.round((spmScore + kdrScore + mmrScore + dpmScore) * s.matchmakerValue);
}

function defaultRow() {
  return {
    xp: 0,
    level: 1,
    prestige_xp: 0,
    prestige_level: 0,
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

export function createProgression(auth) {
  function account(profileId) {
    const found = auth.findAccount(profileId);
    if (!found) throw new Error(`no player ${profileId}`);
    return found;
  }

  /// The legacy opt-in and its XP progress, and the current period's daily challenges (drawn and
  /// saved when the period changed).
  function challengeState(profileId, now = Date.now()) {
    const saved = JSON.parse(auth.challengeState(profileId) ?? "{}");
    const state = {
      legacy: { optedIn: saved.legacy?.optedIn ?? null, progress: saved.legacy?.progress ?? {} },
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

  /// Advances the opted-in legacy group by earned XP and the daily challenges by statistic deltas.
  /// Returns the daily XP reward and the store items of completed legacy groups.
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

  /// Revokes the legacy challenge rewards the player has not earned, so those items stay locked
  /// until their challenge is done. Returns the revoked store UIDs.
  function relockChallenges(profileId) {
    const { legacy } = challengeState(profileId);
    const stats = new Map(auth.playerStats(profileId).map(({ stat_uid, value }) => [stat_uid, value]));
    const earned = (group) => (group.optIn ? legacy.progress[group.groupUid] ?? 0 : stats.get(group.statUid) ?? 0) >= group.threshold;
    const kept = new Set(DATA.legacyChallenges.filter(earned).flatMap(({ rewardStoreUids }) => rewardStoreUids));
    const locked = [...new Set(DATA.legacyChallenges.flatMap(({ rewardStoreUids }) => rewardStoreUids))]
      .filter((uid) => !kept.has(uid));
    auth.revokeItems(profileId, locked);
    return locked;
  }

  function loadRow(profileId) {
    return auth.progression(profileId) ?? defaultRow();
  }

  function snapshot(profileId) {
    const row = loadRow(profileId);
    const factionPlaytime = JSON.parse(row.faction_playtime || "{}");
    const statHistory = JSON.parse(row.stat_history || "[]");
    const weapons = Object.fromEntries(
      auth.weaponProgressions(profileId).map(({ weapon_uid, xp, level }) => [weapon_uid, { xp, level }])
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
    const minutes = Math.max(row.playtime_seconds / 60, 1 / 60);
    const spm = row.matches_played > 0 ? row.score / minutes : 0;
    const dpm = row.matches_played > 0 ? row.damage / minutes : 0;
    const kdr = row.matches_played > 0 ? row.kills / Math.max(row.deaths, 1) : 0;
    const wlr = row.matches_played > 0 ? row.wins / Math.max(row.losses, 1) : 0;
    const skillRating = row.matches_played > 0
      ? computeSkillRating({ spm, kdr, mmr: row.mmr, dpm })
      : 0;
    return {
      xp: row.xp,
      level: row.level,
      prestigeXp: row.prestige_xp,
      prestigeLevel: row.prestige_level,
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

  function characterMasteryRewards(character, beforeXp, afterXp) {
    const before = Math.floor(beforeXp / CHARACTER_XP_PER_LEVEL);
    const after = Math.floor(afterXp / CHARACTER_XP_PER_LEVEL);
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
    get(profileId) {
      const id = account(profileId).id;
      return snapshot(id);
    },

    grantXp(profileId, amountText) {
      const id = account(profileId).id;
      const amount = safeInt(Number(amountText), 1, 100_000_000);
      const row = loadRow(id);
      const xpBefore = row.xp;
      const levelBefore = row.level;
      row.xp += amount;
      row.level = playerLevelFromXp(row.xp);
      auth.saveProgression(id, row);
      const { unlocked } = advanceChallenges(id, amount, new Map());
      return { xpBefore, levelBefore, xpAfter: row.xp, levelAfter: row.level, unlocked };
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
      const amount = safeInt(Number(amountText), 1, 100_000_000);
      const existing = auth.weaponProgressions(id).find((w) => w.weapon_uid === weaponUid);
      const xpBefore = existing?.xp ?? 0;
      const levelBefore = existing?.level ?? 1;
      const xpAfter = xpBefore + amount;
      const levelAfter = weaponLevelFromXp(xpAfter);
      auth.saveWeaponProgressions(id, [{ weapon_uid: weaponUid, xp: xpAfter, level: levelAfter }]);
      const unlocked = unlockMasterySkins(id, weaponUid, levelAfter);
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

    recordMatch(profileId, json) {
      const id = account(profileId).id;
      let input;
      try { input = JSON.parse(json); } catch { throw new Error("match-complete expects JSON"); }
      if (!input || typeof input !== "object" || Array.isArray(input)) throw new Error("invalid match payload");

      const xpGained = safeInt(input.xpGained ?? 0, 0, 1_000_000);
      const kills = safeInt(input.kills ?? 0, 0, 10_000);
      const deaths = safeInt(input.deaths ?? 0, 0, 10_000);
      const assists = safeInt(input.assists ?? 0, 0, 10_000);
      const score = safeInt(input.score ?? 0, 0, 10_000_000);
      const damage = safeInt(input.damage ?? 0, 0, 100_000_000);
      const playtimeSeconds = safeInt(input.playtimeSeconds ?? 0, 0, 86_400);
      const won = Boolean(input.won);
      const lost = Boolean(input.lost);
      const mvp = Boolean(input.mvp);
      const statDeltas = Object.entries(input.statDeltas ?? {})
        .filter(([uid]) => UID.test(uid) && !Object.hasOwn(DATA.characterMastery, uid))
        .map(([uid, delta]) => [uid, safeInt(delta, 0, 1_000_000)]);
      const characterXp = Object.entries(input.characterXp ?? {})
        .filter(([uid]) => Object.hasOwn(DATA.characterMastery, uid))
        .map(([uid, delta]) => [uid, safeInt(delta, 0, 1_000_000)]);

      const row = loadRow(id);
      const xpBefore = row.xp;
      const levelBefore = row.level;
      const challenges = advanceChallenges(id, xpGained, new Map(statDeltas));

      // Update player XP & level; completed daily challenges add their reward.
      row.xp += xpGained + challenges.xpReward;
      row.level = playerLevelFromXp(row.xp);
      row.matches_played += 1;
      if (won) row.wins += 1;
      else if (lost) row.losses += 1;
      row.kills += kills;
      row.deaths += deaths;
      row.assists += assists;
      row.score += score;
      row.damage += damage;
      row.playtime_seconds += playtimeSeconds;

      // Update per-faction playtime
      const factionPlaytime = JSON.parse(row.faction_playtime || "{}");
      if (input.factionPlaytime && typeof input.factionPlaytime === "object") {
        for (const [faction, seconds] of Object.entries(input.factionPlaytime)) {
          if (!/^\d+$/u.test(faction)) continue;
          const sec = safeInt(seconds, 0, 86_400);
          factionPlaytime[faction] = (factionPlaytime[faction] ?? 0) + sec;
        }
      }
      row.faction_playtime = JSON.stringify(factionPlaytime);

      // Per-match metrics & MMR adjustment (clamped [0, mmrCap])
      const matchMinutes = Math.max(playtimeSeconds / 60, 1 / 60);
      const matchSpm = score / matchMinutes;
      const matchDpm = damage / matchMinutes;
      const matchKdr = kills / Math.max(deaths, 1);
      const matchWlr = won ? 1 : 0;
      const performanceDelta = (won ? 1.5 : lost ? -1.0 : 0.25)
        + clamp((matchKdr - 1.0) * 0.75, -1.5, 2.0)
        + clamp((matchSpm - DATA.skillRating.spmAvg) / 350, -1.0, 1.5);
      row.mmr = clamp(row.mmr + performanceDelta, 0, DATA.skillRating.mmrCap);
      const matchSkillRating = computeSkillRating({
        spm: matchSpm,
        kdr: matchKdr,
        mmr: row.mmr,
        dpm: matchDpm,
      });

      const history = JSON.parse(row.stat_history || "[]");
      history.push({
        wlr: Math.round(matchWlr * 100),
        kdr: Math.round(matchKdr * 100),
        spm: Math.round(matchSpm * 100),
        dpm: Math.round(matchDpm * 100),
        mmr: matchSkillRating,
      });
      const limit = DATA.skillRating.historyLimit ?? 50;
      if (history.length > limit) history.splice(0, history.length - limit);
      row.stat_history = JSON.stringify(history);

      auth.saveProgression(id, row);

      // Update weapon XP & check mastery skin unlocks
      const existingWeapons = new Map(auth.weaponProgressions(id).map((w) => [w.weapon_uid, w]));
      const weaponUpdates = [];
      const newlyUnlocked = [...challenges.unlocked];
      if (input.weaponXp && typeof input.weaponXp === "object") {
        const toSave = [];
        for (const [weaponUid, delta] of Object.entries(input.weaponXp)) {
          if (!UID.test(weaponUid)) continue;
          const gained = safeInt(delta, 0, 1_000_000);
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
        if (toSave.length) auth.saveWeaponProgressions(id, toSave);
      }

      // Evaluate badges & custom stat deltas
      const statsMap = new Map(auth.playerStats(id).map(({ stat_uid, value }) => [stat_uid, value]));
      const unlockedBadges = evaluateBadges(id, statsMap, {
        won, mvp, statDeltas, characterXp,
      });
      newlyUnlocked.push(...unlockedBadges);

      // Save last match result for Profile -> Last Match Results
      if (input.lastMatchResult && typeof input.lastMatchResult === "object") {
        auth.saveLastMatchResult(id, JSON.stringify(input.lastMatchResult));
      }

      return {
        xpBefore,
        levelBefore,
        xpAfter: row.xp,
        levelAfter: row.level,
        matchSkillRating,
        dailyXp: challenges.xpReward,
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
          auth.deleteProgression(id);
          relockChallenges(id);
          break;
        case "challenges":
          auth.saveChallengeState(id, "{}");
          relockChallenges(id);
          break;
        case "player": {
          const row = loadRow(id);
          row.xp = 0;
          row.level = 1;
          row.prestige_xp = 0;
          row.prestige_level = 0;
          auth.saveProgression(id, row);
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
        case "last_match":
          auth.deleteLastMatchResult(id);
          break;
        default:
          throw new Error(`Unknown reset scope ${JSON.stringify(scope)}; expected all, player, weapons, weapons:<uid>, badges, challenges, stats, or last_match`);
      }
      return snapshot(id);
    },
  });
}
