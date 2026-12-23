// Profile pictures. The client asks `avatars.ubisoft.com/<profile>/default_146_146.png` for every player it shows and
// cannot be told another address, so the backend fetches the picture of the account's sign-in provider for it.
import { fillTransparency } from "./png.js";

/// The picture hosts of the sign-in providers. A new provider stores its `avatar_url` with the account and adds its
/// host here; nothing else depends on the provider.
const PROVIDER_HOSTS = new Set([
  "cdn.discordapp.com",
  "avatars.steamstatic.com", "avatars.akamai.steamstatic.com", "avatars.cloudflare.steamstatic.com", "avatars.fastly.steamstatic.com",
]);
const PROFILE_AVATAR = /^\/([0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12})\/[a-z0-9_]+\.png$/iu;
/// The colour of a player's row in the social menu. The game's widget (`bc_ui_profile_picture`) draws a white plate behind
/// each picture, so transparent parts would show white.
const ROW_COLOUR = [0x38, 0x3f, 0x45];
const MAX_BYTES = 1024 * 1024;
const MAX_CACHED = 256;
const FRESH_MS = 60 * 60_000;
const RETRY_MS = 5 * 60_000;
const TIMEOUT_MS = 5_000;

/// What a player without a picture gets: the client needs valid image bytes, or its task fails.
const PLACEHOLDER = Object.freeze({ type: "image/png", body: Buffer.from(
  "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVQIHWP4z8DwHwAFgAI/ScL7WQAAAABJRU5ErkJggg==", "base64") });

function imageType(body) {
  if (body.subarray(0, 8).equals(Buffer.from("89504e470d0a1a0a", "hex"))) return "image/png";
  if (body[0] === 0xff && body[1] === 0xd8 && body[2] === 0xff) return "image/jpeg";
  return null;
}

/// The address as the provider serves it, or null for one that is not a known provider's.
export function providerAvatar(value) {
  if (typeof value !== "string" || !URL.canParse(value)) return null;
  const url = new URL(value);
  return url.protocol === "https:" && !url.port && !url.username && !url.password && PROVIDER_HOSTS.has(url.hostname) ? url.href : null;
}

async function readLimited(response) {
  const parts = [];
  let size = 0;
  for await (const part of response.body) {
    size += part.length;
    if (size > MAX_BYTES) throw new Error("the picture is too large");
    parts.push(part);
  }
  return Buffer.concat(parts);
}

/// `avatarUrl(profile)` gives the address stored with the account, if any.
export function createAvatars({ avatarUrl, fetchImpl = globalThis.fetch, logger = null, now = Date.now }) {
  // By address, not by profile: a new sign-in with another picture takes effect at once.
  const cache = new Map();

  async function load(url) {
    try {
      const response = await fetchImpl(url, { redirect: "error", signal: AbortSignal.timeout(TIMEOUT_MS) });
      if (!response.ok) throw new Error(`the provider answered ${response.status}`);
      const body = await readLimited(response);
      const type = imageType(body);
      if (!type) throw new Error("the answer is no PNG or JPEG picture");
      return { type, body: type === "image/png" ? fillTransparency(body, ROW_COLOUR) : body };
    } catch (error) {
      logger?.warn("avatar.unavailable", { host: new URL(url).hostname, error: error.message });
      return null;
    }
  }

  function picture(url) {
    const known = cache.get(url);
    if (known && known.until > now()) return known.picture;
    cache.delete(url);
    const entry = { until: now() + FRESH_MS, picture: null };
    entry.picture = load(url).then(loaded => {
      if (!loaded) entry.until = now() + RETRY_MS;
      return loaded;
    });
    cache.set(url, entry);
    if (cache.size > MAX_CACHED) cache.delete(cache.keys().next().value);
    return entry.picture;
  }

  /// The picture for a request's path. Bots and accounts without one get the placeholder.
  return async function avatar(pathname) {
    const profile = PROFILE_AVATAR.exec(pathname)?.[1].toLowerCase();
    const url = profile && providerAvatar(avatarUrl(profile));
    return url && await picture(url) || PLACEHOLDER;
  };
}
