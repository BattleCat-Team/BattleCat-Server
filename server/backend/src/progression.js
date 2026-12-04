// Player progression, weapon progression, mastery unlocks, badges/challenges, career stats and
// skill rating. Values come from data/content/progression.json (extracted from game assets).
import fs from "node:fs";
import path from "node:path";
import buildPolicy from "./build-policy.cjs";

const DATA = JSON.parse(fs.readFileSync(path.join(buildPolicy.DATA_DIRECTORY, "content/progression.json"), "utf8"));
const UID = /^[0-9A-F]{32}$/u;

const clamp = (value, min, max) => Math.max(min, Math.min(max, value));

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
    const lastMatch = auth.lastMatchResult(profileId);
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

  function evaluateBadges(profileId, statsMap, match) {
    // Award progress toward badge stats that correspond to match/career milestones.
    const newlyUnlocked = [];
    const changedStats = new Map();
    const bump = (statUid, amount) => {
      if (amount <= 0) return;
      const next = (statsMap.get(statUid) ?? 0) + amount;
      statsMap.set(statUid, next);
      changedStats.set(statUid, next);
    };
    const setMax = (statUid, value) => {
      if (value <= (statsMap.get(statUid) ?? 0)) return;
      statsMap.set(statUid, value);
      changedStats.set(statUid, value);
    };

    // Match-level badge triggers (kills, assists, wins, damage, healing, captures, mvp, streak).
    for (const badge of DATA.badges) {
      const name = badge.name.toLowerCase();
      if (match.won && (name.includes("win") || name.includes("victory"))) bump(badge.statUid, 1);
      else if (match.mvp && name.includes("mvp")) bump(badge.statUid, 1);
      else if (match.kills >= 10 && name.includes("kill")) setMax(badge.statUid, match.kills);
      else if (match.headshots >= 3 && name.includes("headshot")) bump(badge.statUid, match.headshots);
      else if (match.assists >= 5 && name.includes("assist")) bump(badge.statUid, match.assists);
      else if (match.captures >= 1 && (name.includes("capture") || name.includes("objective"))) bump(badge.statUid, match.captures);
      else if (match.healing >= 100 && name.includes("heal")) bump(badge.statUid, match.healing);
      else if (match.bestStreak >= 5 && name.includes("streak")) setMax(badge.statUid, match.bestStreak);

      if ((statsMap.get(badge.statUid) ?? 0) >= badge.threshold) {
        newlyUnlocked.push(badge.rewardStoreUid);
      }
    }

    // Apply any explicit stat deltas supplied by the game server (e.g. medals, challenges).
    if (match.statDeltas && typeof match.statDeltas === "object") {
      for (const [uid, delta] of Object.entries(match.statDeltas)) {
        if (!UID.test(uid)) continue;
        const amount = safeInt(delta, 0, 1_000_000);
        if (amount > 0) bump(uid, amount);
      }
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
      return { xpBefore, levelBefore, xpAfter: row.xp, levelAfter: row.level };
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

    recordMatch(profileId, json) {
      const id = account(profileId).id;
      let input;
      try { input = JSON.parse(json); } catch { throw new Error("match-complete expects JSON"); }
      if (!input || typeof input !== "object" || Array.isArray(input)) throw new Error("invalid match payload");

      const xpGained = safeInt(input.xpGained ?? 0, 0, 1_000_000);
      const kills = safeInt(input.kills ?? 0, 0, 10_000);
      const deaths = safeInt(input.deaths ?? 0, 0, 10_000);
      const assists = safeInt(input.assists ?? 0, 0, 10_000);
      const headshots = safeInt(input.headshots ?? 0, 0, 10_000);
      const score = safeInt(input.score ?? 0, 0, 10_000_000);
      const damage = safeInt(input.damage ?? 0, 0, 100_000_000);
      const healing = safeInt(input.healing ?? 0, 0, 100_000_000);
      const captures = safeInt(input.captures ?? 0, 0, 10_000);
      const bestStreak = safeInt(input.bestStreak ?? 0, 0, 10_000);
      const playtimeSeconds = safeInt(input.playtimeSeconds ?? 0, 0, 86_400);
      const won = Boolean(input.won);
      const lost = Boolean(input.lost);
      const mvp = Boolean(input.mvp);

      const row = loadRow(id);
      const xpBefore = row.xp;
      const levelBefore = row.level;

      // Update player XP & level
      row.xp += xpGained;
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
      const newlyUnlocked = [];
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
        won, mvp, kills, headshots, assists, captures, healing, bestStreak,
        statDeltas: input.statDeltas,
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
        case "badges":
          auth.deletePlayerStats(id);
          break;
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
          throw new Error(`Unknown reset scope ${JSON.stringify(scope)}; expected all, player, weapons, weapons:<uid>, badges, stats, or last_match`);
      }
      return snapshot(id);
    },
  });
}
