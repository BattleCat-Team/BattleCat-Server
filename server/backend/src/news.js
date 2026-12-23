import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import ubi from "./ubi.cjs";

const spaceId = ubi.SPACE_ID;
const defaultFile = fileURLToPath(new URL("../config/news.json", import.meta.url));
const defaultAssets = fileURLToPath(new URL("../assets/news/", import.meta.url));
const imageName = /^[A-Za-z0-9][A-Za-z0-9_-]*\.(?:png|jpg|jpeg)$/u;
/// Where the menu shows a news item: "Main menu" is the news feed on the profile tab, "Popup"
/// the popup after start and the tile above Play that reopens it. The others are the client's
/// remaining placement names (menu code `1ac79e0`, `19f70d0`). The index is part of the ID.
const PLACEMENTS = Object.freeze(["Main menu", "Popup", "Patch Notes", "Ranked Mode FAQ", "Pause menu",
  "Vanity menu store", "Vanity store events", "Vanity store spotlight", "Maintenance"]);
const languageKey = /^[a-z]{2}(?:-[A-Z]{2})?$/u;

/// A text or image is one string for every language, or strings by language ("de") or locale
/// ("de-DE") with an "en" fallback.
function localized(value, valid) {
  if (typeof value === "string") return valid(value);
  if (!value || typeof value !== "object" || Array.isArray(value) || typeof value.en !== "string") return false;
  return Object.entries(value).every(([key, text]) => languageKey.test(key) && typeof text === "string" && valid(text));
}

function pick(value, locale) {
  return typeof value === "string" ? value : value[locale] ?? value[locale.slice(0, 2)] ?? value.en;
}

export function createNewsService(config, logger) {
  const filename = config.newsFile ?? defaultFile;
  const assets = config.newsAssetsDirectory ?? defaultAssets;
  let entries = [], lastError;
  function reload() {
    try {
      if (fs.statSync(filename).size > 131072) throw new Error("news.json must be smaller than 128 KiB");
      const data = JSON.parse(fs.readFileSync(filename, "utf8"));
      if (!Array.isArray(data.news) || data.news.length > 32) throw new Error("news.json needs a news list with at most 32 entries");
      const ids = new Set();
      for (const item of data.news) {
        if (!item || !/^[1-9]\d{0,7}$/u.test(item.id) || ids.has(item.id)) throw new Error("News IDs must be unique positive numbers of up to 8 digits stored as strings");
        ids.add(item.id);
        if (!localized(item.title, text => text.trim() !== "" && text.length <= 160) ||
            !localized(item.body, text => text.length <= 3000))
          throw new Error("Each news entry needs a title and body, as text or by language with an \"en\" entry");
        if (!localized(item.image, name => imageName.test(name))) throw new Error("Each news entry needs a PNG or JPEG filename from assets/news");
        if (!Array.isArray(item.placements) || !item.placements.length || new Set(item.placements).size !== item.placements.length ||
            item.placements.some(placement => !PLACEMENTS.includes(placement)))
          throw new Error(`Each news entry needs placements from ${PLACEMENTS.join(", ")}`);
        if (!Number.isFinite(Date.parse(item.publishedAt)) || !Number.isFinite(Date.parse(item.expiresAt)) ||
            Date.parse(item.expiresAt) <= Date.parse(item.publishedAt)) throw new Error("News publication and expiry dates must be valid and ordered");
      }
      entries = data.news;
      lastError = undefined;
    } catch (error) {
      if (lastError !== error.message) logger.warn("news.invalid_config", { message: error.message });
      lastError = error.message;
    }
  }
  const mediaCache = new Map();
  function match(method, url, headers, identity) {
    if (method !== "GET") return null;
    const image = /^\/revival\/news\/media\/([^/]+)$/u.exec(url.pathname);
    if (image) {
      if (!imageName.test(image[1])) return { status: 404, body: { error: "image_not_found" } };
      try {
        const file = path.join(assets, image[1]);
        const stat = fs.statSync(file);
        if (stat.size > 8388608) throw new Error("Image is too large");
        let cached = mediaCache.get(image[1]);
        if (!cached || cached.mtimeMs !== stat.mtimeMs) {
          cached = { mtimeMs: stat.mtimeMs, body: fs.readFileSync(file) };
          if (mediaCache.size >= 32) mediaCache.delete(mediaCache.keys().next().value);
          mediaCache.set(image[1], cached);
        }
        return { status: 200, body: cached.body, headers: {
          "content-type": image[1].endsWith(".png") ? "image/png" : "image/jpeg",
          "cache-control": "public, max-age=300",
        } };
      } catch { return { status: 404, body: { error: "image_not_found" } }; }
    }
    const scope = /^\/v1\/(?:spaces\/([^/]+)\/)?news$/u.exec(url.pathname);
    if (!scope) return null;
    reload();
    const requestedSpace = scope[1] ?? url.searchParams.get("spaceId") ?? spaceId;
    const now = Date.now();
    const locale = /^[a-z]{2}-[A-Z]{2}$/u.test(headers["ubi-localecode"] ?? "") ? headers["ubi-localecode"] : "en-US";
    const timestamp = value => ubi.ubiTime(Date.parse(value));
    return { status: 200, headers: { "cache-control": "no-store" }, body: { news: requestedSpace !== spaceId ? [] :
      entries.filter(item => item.enabled !== false && Date.parse(item.publishedAt) <= now && Date.parse(item.expiresAt) > now)
        // The client needs one item per placement, each with its own numeric ID.
        .flatMap((item, index) => item.placements.map(placement => ({ profileId: identity?.userId ?? "NULL", spaceId,
          newsId: String(Number(item.id) * 10 + PLACEMENTS.indexOf(placement)),
          type: "NewsFeed", placement, priority: entries.length - index, displayTime: 10,
          publicationDate: timestamp(item.publishedAt), expirationDate: timestamp(item.expiresAt), locale,
          title: pick(item.title, locale), body: pick(item.body, locale), summary: pick(item.title, locale),
          mediaURL: `https://public-ubiservices.ubi.com/revival/news/media/${pick(item.image, locale)}`, mediaType: "Image",
          links: [], obj: {}, tags: [],
        }))) } };
  }
  return { match };
}
