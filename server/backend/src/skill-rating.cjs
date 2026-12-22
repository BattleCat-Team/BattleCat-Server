"use strict";
// The skill rating of the career page, and what team balancing makes of it.
const fs = require("node:fs");
const path = require("node:path");
const { DATA_DIRECTORY } = require("./build-policy.cjs");

const RULES = JSON.parse(fs.readFileSync(path.join(DATA_DIRECTORY, "content/progression.json"), "utf8")).skillRating;
/// The rating assumed for a player without matches: what players here have after their first ones.
const NEWCOMER = 150;
/// The playtime after which a player's own numbers count as much as that assumption.
const TRUST_MINUTES = 30;

const clamp = (value, min, max) => Math.max(min, Math.min(max, value));

/// Exact XDSkillRating formula from skill_rating_dictionary.mdict. An average player has 100.
function computeSkillRating({ spm, kdr, mmr, dpm }) {
  const part = (value, name) => (clamp(value, 0, RULES[`${name}Cap`]) / RULES[`${name}Avg`]) * RULES[`${name}Weight`];
  return Math.round((part(spm, "spm") + part(kdr, "kdr") + part(mmr, "mmr") + part(dpm, "dpm")) * RULES.matchmakerValue);
}

/// The rating teams are balanced by: a few minutes of play say little, so it starts at a newcomer's.
/// `row`: the player's `player_progression` row, if any.
function balanceRating(row) {
  const minutes = (row?.playtime_seconds ?? 0) / 60;
  if (!minutes) return NEWCOMER;
  const rating = computeSkillRating({ spm: row.score / minutes, dpm: row.damage / minutes,
    kdr: row.kills / Math.max(row.deaths, 1), mmr: row.mmr });
  return Math.round((rating * minutes + NEWCOMER * TRUST_MINUTES) / (minutes + TRUST_MINUTES));
}

module.exports = { NEWCOMER, computeSkillRating, balanceRating };
