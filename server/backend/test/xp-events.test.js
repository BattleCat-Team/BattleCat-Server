import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { openAccountStore } from "../src/auth/store.js";
import { createProgression } from "../src/progression.js";

const PROG_DATA = JSON.parse(fs.readFileSync(path.resolve("data/content/progression.json"), "utf8"));

function withProgression(fn) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "bc-xp-events-"));
  const store = openAccountStore(path.join(dir, "accounts.sqlite"));
  const now = Date.now();
  try {
    const user = store.openProfile("XpTester", now);
    const auth = {
      findAccount: (id) => store.findById(id),
      grantItems: (id, stores) => store.grantItems(id, stores),
      inventory: (id) => store.inventory(id),
      progression: (id) => store.progression(id),
      saveProgression: (id, row) => store.saveProgression(id, row),
      weaponProgressions: (id) => store.weaponProgressions(id),
      saveWeaponProgressions: (id, entries) => store.saveWeaponProgressions(id, entries),
      playerStats: (id) => store.playerStats(id),
      savePlayerStats: (id, entries) => store.savePlayerStats(id, entries),
      lastMatchResult: (id) => store.lastMatchResult(id),
      saveLastMatchResult: (id, json) => store.saveLastMatchResult(id, json, now),
      deleteWeaponProgression: (id, uid) => store.deleteWeaponProgression(id, uid),
      deletePlayerStats: (id) => store.deletePlayerStats(id),
      deleteLastMatchResult: (id) => store.deleteLastMatchResult(id),
      deleteProgression: (id) => store.deleteProgression(id),
      revokeItems: (id, stores) => store.revokeItems(id, stores),
      challengeState: (id) => store.challengeState(id),
      saveChallengeState: (id, state) => store.saveChallengeState(id, state),
      prestigeState: (id) => store.prestigeState(id),
      savePrestigeState: (id, state) => store.savePrestigeState(id, state),
    };
    fn(createProgression(auth), user.id);
  } finally {
    store.close();
    fs.rmSync(dir, { recursive: true, force: true });
  }
}

function sampleMatch(weaponUid, charUid) {
  return JSON.stringify({
    xpGained: 1000,
    won: true,
    lost: false,
    mvp: false,
    kills: 10,
    deaths: 5,
    assists: 2,
    headshots: 2,
    score: 2000,
    damage: 1500,
    healing: 0,
    captures: 0,
    bestStreak: 3,
    playtimeSeconds: 300,
    statDeltas: {},
    characterXp: { [charUid]: 400 },
    factionPlaytime: {},
    weaponXp: { [weaponUid]: 500 },
    lastMatchResult: {},
  });
}

test("double XP events toggle weapon, player and character XP independently", () => {
  const weaponUid = "6ACD23B05EDFC45A000330FD32B42D10"; // ACR 6.8
  const charUid = Object.keys(PROG_DATA.characterMastery)[0];

  withProgression((progression, profileId) => {
    assert.deepEqual(progression.getXpEvents(), { weapon: false, player: false, character: false });

    const base = progression.recordMatch(profileId, sampleMatch(weaponUid, charUid));
    assert.equal(base.xpAfter - base.xpBefore, 1000 + base.dailyXp);
    assert.equal(base.weaponUpdates[0].xpAfter - base.weaponUpdates[0].xpBefore, 500);
    assert.equal(base.progression.characterXp[charUid], 400);

    assert.deepEqual(
      progression.setXpEvents({ weapon: true, player: false, character: false }),
      { weapon: true, player: false, character: false },
    );
    const w2 = progression.recordMatch(profileId, sampleMatch(weaponUid, charUid));
    assert.equal(w2.xpAfter - w2.xpBefore, 1000 + w2.dailyXp);
    assert.equal(w2.weaponUpdates[0].xpAfter - w2.weaponUpdates[0].xpBefore, 1000);
    assert.equal(w2.progression.characterXp[charUid], 800);

    progression.setXpEvents({ weapon: false, player: true, character: true });
    const pc2 = progression.recordMatch(profileId, sampleMatch(weaponUid, charUid));
    assert.equal(pc2.xpAfter - pc2.xpBefore, 2000 + pc2.dailyXp);
    assert.equal(pc2.weaponUpdates[0].xpAfter - pc2.weaponUpdates[0].xpBefore, 500);
    assert.equal(pc2.progression.characterXp[charUid], 1600);
  });
});

test("mastery covers every weapon with levels and the Wolves", () => {
  assert.deepEqual(Object.keys(PROG_DATA.weaponMedals).sort(), Object.keys(PROG_DATA.weaponMastery.weapons).sort());
  const wolf = "C520FEC060392FD700050A09BA12D0CE";
  const [bronze, silver] = PROG_DATA.characterMastery[wolf].rewards;
  assert.deepEqual([bronze.level, silver.level], [100, 200]);
  withProgression((progression, profileId) => {
    const xp = 100 * PROG_DATA.characterXp.perLevel;
    assert.deepEqual(progression.grantCharacterXp(profileId, wolf, xp - 1).unlocked, []);
    const delta = progression.recordMatch(profileId, sampleMatch("6ACD23B05EDFC45A000330FD32B42D10", wolf));
    assert.ok(delta.newlyUnlocked.includes(bronze.storeUid));
  });
});
