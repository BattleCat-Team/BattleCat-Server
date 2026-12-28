"use strict";
// Matches run on a player's PC, so the progress it reports is limited to what play can earn: a rate per
// minute, a ceiling per match and one per hour.
const HOUR = 3600_000;
const DEFAULT_LIMITS = Object.freeze({ maxXpPerMinute: 1500, maxMatchXp: 25_000, maxWeaponXpPerMatch: 15_000,
  maxHourlyXp: 60_000, minMatchSeconds: 30 });
/// Above the number of statistics a match can count, so none of a real match is dropped.
const MAX_STATS = 256;
const amount = value => Math.max(0, Math.trunc(Number(value) || 0));

class XpGuard {
  constructor({ limits = DEFAULT_LIMITS, clock = Date.now } = {}) {
    this.limits = { ...DEFAULT_LIMITS, ...limits };
    this.clock = clock;
    this.hours = new Map();
  }

  /// The running totals of one player's stay in one match.
  account(joinedAt = this.clock()) { return { joinedAt, player: 0, weapons: new Map(), characters: new Map() }; }

  cap(account, perMatch) {
    const seconds = (this.clock() - account.joinedAt) / 1000;
    if (seconds < this.limits.minMatchSeconds) return 0;
    return Math.min(perMatch, Math.ceil(Math.max(seconds, 60) / 60 * this.limits.maxXpPerMinute));
  }

  hour(profile) {
    const now = this.clock();
    for (const [key, entry] of this.hours) if (entry.until <= now) this.hours.delete(key);
    if (!this.hours.has(profile)) this.hours.set(profile, { used: 0, until: now + HOUR });
    return this.hours.get(profile);
  }

  player(account, profile, requested) {
    const hour = this.hour(profile);
    const allowed = Math.max(0, Math.min(amount(requested), this.cap(account, this.limits.maxMatchXp) - account.player,
      this.limits.maxHourlyXp - hour.used));
    account.player += allowed;
    hour.used += allowed;
    return allowed;
  }

  item(account, kind, id, requested) {
    const used = account[kind].get(id) ?? 0;
    const perMatch = kind === "weapons" ? this.limits.maxWeaponXpPerMatch : this.limits.maxMatchXp;
    const allowed = Math.max(0, Math.min(amount(requested), this.cap(account, perMatch) - used));
    account[kind].set(id, used + allowed);
    return allowed;
  }

  /// The backend lines that grant a last progress report.
  progress(account, profile, earned) {
    const grants = [];
    const xp = this.player(account, profile, earned.xp);
    if (xp) grants.push(`grant-xp ${profile} ${xp}`);
    for (const [kind, verb] of [["weapons", "grant-weapon-xp"], ["characters", "grant-character-xp"]])
      for (const [id, value] of Object.entries(earned[kind] ?? {}).slice(0, 64)) {
        if (!/^[0-9A-F]{32}$/u.test(id)) continue;
        const allowed = this.item(account, kind, id, value);
        if (allowed) grants.push(`${verb} ${profile} ${id} ${allowed}`);
      }
    return { xp, grants };
  }

  /// What a player who left early did, with the combat stats, challenge statistics and play time limited.
  leave(account, payload) {
    const limited = structuredClone(payload);
    const elapsed = Math.ceil((this.clock() - account.joinedAt) / 1000) + 15;
    limited.playtimeSeconds = Math.min(amount(limited.playtimeSeconds), elapsed);
    if (limited.kills !== undefined) limited.kills = Math.min(amount(limited.kills), 250);
    if (limited.deaths !== undefined) limited.deaths = Math.min(amount(limited.deaths), 250);
    if (limited.assists !== undefined) limited.assists = Math.min(amount(limited.assists), 250);
    if (limited.score !== undefined) limited.score = Math.min(amount(limited.score), 100_000);
    if (limited.damage !== undefined) limited.damage = Math.min(amount(limited.damage), 200_000);
    for (const field of ["statDeltas", "statBests"]) {
      if (limited[field] && typeof limited[field] === "object")
        limited[field] = Object.fromEntries(Object.entries(limited[field]).slice(0, MAX_STATS)
          .map(([uid, value]) => [uid, Math.min(amount(value), 50_000)]));
    }
    return limited;
  }

  /// A match result, limited as an early leave and with its experience limited too.
  result(account, profile, payload) {
    const limited = this.leave(account, payload);
    limited.xpGained = this.player(account, profile, limited.xpGained);
    for (const flag of ["won", "lost", "mvp"]) {
      if (limited[flag] !== undefined) limited[flag] = Boolean(limited[flag]);
    }
    for (const [field, kind] of [["weaponXp", "weapons"], ["characterXp", "characters"]]) {
      if (limited[field] && typeof limited[field] === "object") {
        const clamped = {};
        for (const [id, value] of Object.entries(limited[field]).slice(0, 16)) {
          clamped[id] = this.item(account, kind, id, value);
        }
        limited[field] = clamped;
      }
    }
    return limited;
  }
}

module.exports = { XpGuard, DEFAULT_LIMITS };
