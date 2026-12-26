// The rewards track as the client's battle pass service, and the reward images it downloads.
import { createHash } from "node:crypto";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import storeItems from "../store-items.cjs";
import { shownXp } from "../rewards-track.js";
import ubi from "../ubi.cjs";

const ASSETS = fileURLToPath(new URL("../../assets/items/", import.meta.url));
const IMAGE = /^\/revival\/items\/[0-9a-f]{8}\/([a-z0-9][a-z0-9_-]*\.png)$/u;
const SEASONS = /^\/v\d+\/spaces\/[^/]+\/battlepasses\/seasons(?:\/all)?$/u;
const PROGRESSIONS = /^\/v\d+\/profiles\/[^/]+\/battlepasses\/seasons$/u;
/// A track without dates started then and always has this long to go. The client has no text for a track
/// without an end, and calls one that ended "not available".
const ALWAYS_FROM = Date.UTC(2024, 0, 1);
const ALWAYS_LEFT_MS = 9999.5 * 86_400_000;
const IMAGES = Object.freeze(Object.fromEntries(["seasonBackground", "seasonDescriptionImage", "freeTrackForeground", "freeTrackBackground",
  "premiumTrackForeground", "premiumTrackBackground", "progressionItemIcon", "currencyIcon"].map((name) => [name, ""])));

const guid = (text) => createHash("md5").update(text).digest("hex").replace(/^(.{8})(.{4})(.{4})(.{4})(.{12})$/u, "$1-$2-$3-$4-$5");
const seasonId = (track) => guid(`rewards-track/${track.id}/season`);

const versions = new Map();
/// The client keeps an image as long as its address stays the same, so the address names the contents.
function imageUrl(name) {
  if (!name) return "";
  if (!versions.has(name)) {
    let hash = "";
    try { hash = createHash("sha256").update(fs.readFileSync(path.join(ASSETS, name))).digest("hex").slice(0, 8); } catch { /* No image. */ }
    versions.set(name, hash);
  }
  const hash = versions.get(name);
  return hash && `https://public-ubiservices.ubi.com/revival/items/${hash}/${name}`;
}

function season({ track, art }) {
  const start = ubi.ubiTime(track.startsAt ?? ALWAYS_FROM), end = ubi.ubiTime(track.endsAt ?? Date.now() + ALWAYS_LEFT_MS);
  return {
    id: seasonId(track), applicabilityStartsAt: start, applicabilityEndsAt: end, visibilityStartsAt: start, visibilityEndsAt: end, bankingEndsAt: end,
    battlePassSeasonItemId: guid(`rewards-track/${track.id}/pass`), battlePassSeasonOfferId: null,
    seasonDisplayName: track.name, seasonDisplayDescription: track.description,
    progressionItemId: storeItems.storeItemId(track.progressItem), progressionOfferId: null, progressionItemDisplayName: "XP",
    tiersCount: track.tiers.length, currencyItemId: null, tiersInterval: track.interval, images: IMAGES, primaryStoreLinks: {},
    obj: { BattlePassType: "BattlePass", totalNumPrestigeTiers: 0, numTiersPerPrestige: 0, seasonNum: 3, episodeNum: 1 },
    maximumSeasonRepetitions: 1, tags: [], bankingMode: "auto",
    tiers: track.tiers.map((tier) => ({
      freeRewards: tier.rewards.map(({ item, quantity, name }) => {
        const { rarity = "Common", image } = art[item.store] ?? {};
        const url = imageUrl(image);
        return { displayName: name, displayDescription: "", image: url, thumbnailImage: url, rarity: { displayName: rarity, colorCode: "#ffffff" },
          itemId: storeItems.storeItemId(item.store), quantity, obj: {} };
      }),
      premiumRewards: [], obj: {}, customTierInterval: null, maximumTierRepetitions: 1,
    })),
  };
}

function progression({ track, xp, reached }) {
  const shown = shownXp(track, xp), at = ubi.ubiTime(ALWAYS_FROM);
  return {
    seasonId: seasonId(track), progression: shown, premiumTrackUnlocked: false, lastTierFreeBanked: reached, lastTierFreeBankedAt: reached ? at : null,
    lastTierPremiumBanked: 0, lastTierPremiumBankedAt: null, currentSeasonRepetition: 1, lastTierRepetition: 1,
    tierProgression: shown - reached * track.interval, lastModifiedAt: at, lastTierReached: reached,
    // An object: a list keeps the client loading forever.
    bankableTiers: { free: [], premium: [] },
  };
}

export function createBattlePassService(rewards) {
  return function battlePassService(method, url, identity) {
    if (method !== "GET") return null;
    const image = IMAGE.exec(url.pathname);
    if (image) {
      try {
        return { status: 200, body: fs.readFileSync(path.join(ASSETS, image[1])), headers: { "content-type": "image/png", "cache-control": "public, max-age=31536000, immutable" } };
      } catch { return { status: 404, body: { error: "image_not_found" } }; }
    }
    const seasons = SEASONS.test(url.pathname);
    if (!seasons && !PROGRESSIONS.test(url.pathname)) return null;
    const current = identity ? rewards.current(identity.userId, identity.appBuildId) : null;
    return { status: 200, body: seasons ? { seasons: current ? [season(current)] : [] }
      // A missing progressions array makes the SDK reparse forever and starve later jobs.
      : { progressions: current ? [progression(current)] : [] } };
  };
}
