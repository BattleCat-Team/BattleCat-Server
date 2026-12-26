// Writes the rewards track shipped with the server (server/backend/config/rewards-track.json): every
// cosmetic that no challenge, mastery level or Prestige gives, spread evenly over chapters. The
// hundreds of single-colour weapon skins are left out; a host can add them.
//   node tools/make-rewards-track.mjs [tiers per chapter] [XP per tier]
import fs from "node:fs";
import { createRequire } from "node:module";
import { createHash } from "node:crypto";
import { fileURLToPath } from "node:url";

const require = createRequire(import.meta.url);
const root = new URL("../", import.meta.url);
const read = (file) => JSON.parse(fs.readFileSync(new URL(file, root), "utf8"));
const { BUILDS } = require("../server/backend/src/build-policy.cjs");
const { parseTracks } = await import("../server/backend/src/rewards-track.js");
const [tiersPerChapter = 50, xpPerTier = 5000] = process.argv.slice(2).map(Number);

const build = BUILDS.find((entry) => entry.rewardsTrack);
const items = read(`data/builds/${build.name}/store-items.json`).items;
const art = read(`data/builds/${build.name}/item-art.json`).items;
const progression = read("data/content/progression.json");
/// Store UIDs something else already gives.
const earned = new Set(JSON.stringify([progression.weaponMastery, progression.characterMastery, progression.badges, progression.legacyChallenges])
  .match(/[0-9A-F]{32}/gu));
const TYPES = ["Outfits", "WeaponSkins", "PlayerCards", "Poses", "EmojiPacks", "Reticles"];
const RARITIES = ["Common", "Rare", "Epic", "Legendary"];
const LABELS = { Outfits: "Outfit", WeaponSkins: "Weapon skin", PlayerCards: "Player card", Poses: "Pose", EmojiPacks: "Emoji pack", Reticles: "Reticle" };
const rarity = (item) => art[item.store]?.rarity ?? "Common";
/// The same order in every run, but not the one of the files, which would put a line's skins in a row.
const shuffle = (list) => [...list].sort((a, b) => hash(a.store).localeCompare(hash(b.store)));
const hash = (text) => createHash("md5").update(text).digest("hex");

const seen = new Set();
const pool = items.filter((item) => TYPES.includes(item.category) && item.name && !item.default && !item.unreleased && !earned.has(item.store)
  && RARITIES.includes(rarity(item)) && !/_pres\.|_template\./u.test(item.path) && !/^TEMP/u.test(item.name)
  && !(item.category === "WeaponSkins" && !art[item.store]?.rarity) && !seen.has(item.store) && seen.add(item.store));
// The highest rarities close each quarter of a chapter; everything else is dealt out by type, so
// that each chapter holds the same mix.
const chapters = Array.from({ length: Math.max(1, Math.round(pool.length / tiersPerChapter)) }, () => []);
let next = 0;
for (const level of [...RARITIES].reverse()) for (const type of TYPES)
  for (const item of shuffle(pool.filter((entry) => entry.category === type && rarity(entry) === level))) {
    chapters[next++ % chapters.length].push(item);
  }
const tracks = chapters.map((chapter, index) => {
  const value = (item) => RARITIES.indexOf(rarity(item));
  const best = [...chapter].sort((a, b) => value(b) - value(a) || (a.category === "Outfits" ? -1 : 1));
  const milestones = best.slice(0, Math.floor(chapter.length / 10)).reverse();
  const rest = shuffle(chapter.filter((item) => !milestones.includes(item)));
  const order = chapter.map((_, tier) => (tier + 1) % 10 === 0 && milestones.length ? milestones.shift() : rest.shift());
  return { id: `chapter-${index + 1}`, name: `Chapter ${index + 1}`, xpPerTier,
    tiers: order.map((item) => ({ rewards: [{ item: item.store, note: `${LABELS[item.category]}: ${item.name} (${rarity(item)})` }] })) };
});
const config = { enabled: true, xp: { playerXp: 1, dailyChallenges: 1, perMatch: 0, perWin: 0 }, tracks };
parseTracks(config, { items });
// One line per tier keeps the file readable.
const text = JSON.stringify(config, null, 1).replace(/\{\s+"rewards": \[\s+\{\s+"item": ("[^"]+"),\s+"note": ("(?:[^"\\]|\\.)*")\s+\}\s+\]\s+\}/gu,
  '{ "rewards": [{ "item": $1, "note": $2 }] }');
fs.writeFileSync(fileURLToPath(new URL("server/backend/config/rewards-track.json", root)), `${text}\n`);
const count = (key) => Object.entries(Object.groupBy(pool, key)).map(([name, list]) => `${name} ${list.length}`).join(", ");
console.log(`${pool.length} items in ${tracks.length} chapters of ${Math.min(...tracks.map((track) => track.tiers.length))} to ${tracks[0].tiers.length} tiers, about ${tiersPerChapter * xpPerTier} XP each`);
console.log(count((item) => item.category), "|", count(rarity));
