import { createHash, randomBytes } from "node:crypto";
import { USERNAME_PATTERN, isBlockedUsername } from "./usernames.js";

const DISCORD_AUTHORIZE_URL = "https://discord.com/oauth2/authorize";
const DISCORD_API_BASE = "https://discord.com/api/v10";
const DISCORD_CDN_BASE = "https://cdn.discordapp.com";
const DEFAULT_REDIRECT_URI = "http://127.0.0.1:48291/callback";
const DEFAULT_MAX_USERNAME_CHANGES = 2;
const STATE_TTL_SECONDS = 300;
const MAX_PENDING_STATES = 4096;
const DISCORD_SNOWFLAKE = /^\d{17,22}$/u;
const DISCORD_AVATAR_HASH = /^[A-Za-z0-9_]{1,128}$/u;

export function parseDiscordConfig(values = {}) {
  const clientId = String(values.clientId ?? "").trim();
  const clientSecret = String(values.clientSecret ?? "").trim();
  const guildId = String(values.guildId ?? "").trim();
  const redirectUri = String(values.redirectUri ?? DEFAULT_REDIRECT_URI).trim() || DEFAULT_REDIRECT_URI;
  const rawRoles = Array.isArray(values.roleIds)
    ? values.roleIds.map(id => String(id).trim()).filter(Boolean)
    : String(values.roleIds ?? "").split(",").map(id => id.trim()).filter(Boolean);
  const roleIds = Object.freeze([...new Set(rawRoles)]);
  const rawBypassRoles = Array.isArray(values.queueBypassRoleIds)
    ? values.queueBypassRoleIds.map(id => String(id).trim()).filter(Boolean)
    : String(values.queueBypassRoleIds ?? "").split(",").map(id => id.trim()).filter(Boolean);
  const queueBypassRoleIds = Object.freeze([...new Set(rawBypassRoles)]);
  const rawMaxChanges = values.maxUsernameChanges ?? DEFAULT_MAX_USERNAME_CHANGES;
  const maxUsernameChanges = typeof rawMaxChanges === "number"
    ? rawMaxChanges
    : /^\d+$/.test(String(rawMaxChanges).trim()) ? Number(String(rawMaxChanges).trim()) : NaN;

  return Object.freeze({ clientId, clientSecret, guildId, roleIds, queueBypassRoleIds, redirectUri, maxUsernameChanges });
}

export function validateDiscordConfig(discord) {
  if (!discord.clientId) throw new Error("[Discord] ClientID is required when Mode=discord");
  if (!discord.clientSecret) throw new Error("[Discord] ClientSecret is required when Mode=discord");
  if (!DISCORD_SNOWFLAKE.test(discord.guildId)) throw new Error("[Discord] GuildID must be a Discord server ID (snowflake)");
  for (const roleId of discord.roleIds) {
    if (!DISCORD_SNOWFLAKE.test(roleId)) throw new Error(`[Discord] Invalid role ID in RoleIDs: ${roleId}`);
  }
  for (const roleId of discord.queueBypassRoleIds) {
    if (!DISCORD_SNOWFLAKE.test(roleId)) throw new Error(`[Discord] Invalid role ID in QueueBypassRoleIDs: ${roleId}`);
  }
  const parsed = URL.canParse(discord.redirectUri) ? new URL(discord.redirectUri) : null;
  const loopback = parsed?.protocol === "http:" && parsed.hostname === "127.0.0.1" && Boolean(parsed.port);
  const secure = parsed?.protocol === "https:";
  if (!parsed || (!loopback && !secure) || parsed.username || parsed.password || parsed.search || parsed.hash) {
    throw new Error("[Discord] RedirectURI must be http://127.0.0.1:<port>/<path> or an HTTPS URL without credentials or query");
  }
  if (!Number.isSafeInteger(discord.maxUsernameChanges) || discord.maxUsernameChanges < 0 || discord.maxUsernameChanges > 100) {
    throw new Error("[Discord] MaxUsernameChanges must be a whole number from 0 to 100");
  }
  return discord;
}

export function buildDiscordAvatarUrl(discordId, user, member, guildId) {
  const memberAvatar = typeof member?.avatar === "string" && DISCORD_AVATAR_HASH.test(member.avatar) ? member.avatar : "";
  if (memberAvatar) {
    return `${DISCORD_CDN_BASE}/guilds/${guildId}/users/${discordId}/avatars/${memberAvatar}.png?size=256`;
  }
  const userAvatar = typeof user?.avatar === "string" && DISCORD_AVATAR_HASH.test(user.avatar) ? user.avatar : "";
  if (userAvatar) {
    return `${DISCORD_CDN_BASE}/avatars/${discordId}/${userAvatar}.png?size=256`;
  }
  const discriminator = typeof user?.discriminator === "string" ? user.discriminator : "";
  const index = /^\d{1,4}$/u.test(discriminator) && discriminator !== "0"
    ? Number(discriminator) % 5
    : Number((BigInt(discordId) >> 22n) % 6n);
  return `${DISCORD_CDN_BASE}/embed/avatars/${index}.png`;
}

function base64url(buffer) {
  return buffer.toString("base64url");
}

export function sanitizeDisplayName(candidates, discordId) {
  const list = Array.isArray(candidates) ? candidates : [candidates];
  for (const raw of list) {
    if (typeof raw !== "string" || !raw.isWellFormed()) continue;
    const cleaned = raw
      .normalize("NFKD")
      .replace(/\p{Mn}/gu, "")
      .trim()
      .replace(/\s+/gu, "_")
      .replace(/[^A-Za-z0-9_.-]/gu, "")
      .replace(/_+/gu, "_")
      .replace(/^[^A-Za-z0-9]+/u, "")
      .slice(0, 24)
      .replace(/[_.-]+$/u, "");
    if (USERNAME_PATTERN.test(cleaned) && !isBlockedUsername(cleaned)) return cleaned;
  }
  return `Discord_${discordId.slice(-6)}`;
}

export function createDiscordOAuth({ config, AuthError, now = () => Math.floor(Date.now() / 1000), fetchImpl = globalThis.fetch }) {
  const settings = validateDiscordConfig(parseDiscordConfig(config));
  const pending = new Map();

  function prune(time) {
    for (const [key, entry] of pending) {
      if (entry.expiresAt <= time) pending.delete(key);
    }
  }

  function startFlow() {
    const time = now();
    prune(time);
    if (pending.size >= MAX_PENDING_STATES) {
      throw new AuthError(503, "authentication_busy", "Too many Discord sign-ins in progress. Please try again.", 5);
    }
    const state = base64url(randomBytes(24));
    const codeVerifier = base64url(randomBytes(32));
    const codeChallenge = base64url(createHash("sha256").update(codeVerifier).digest());
    pending.set(state, { codeVerifier, expiresAt: time + STATE_TTL_SECONDS });

    const authorize = new URL(DISCORD_AUTHORIZE_URL);
    authorize.searchParams.set("client_id", settings.clientId);
    authorize.searchParams.set("response_type", "code");
    authorize.searchParams.set("redirect_uri", settings.redirectUri);
    authorize.searchParams.set("scope", "identify guilds.members.read");
    authorize.searchParams.set("state", state);
    authorize.searchParams.set("code_challenge", codeChallenge);
    authorize.searchParams.set("code_challenge_method", "S256");

    return {
      authorizeUrl: authorize.toString(),
      state,
      redirectUri: settings.redirectUri,
    };
  }

  async function discordRequest(url, options) {
    let response;
    try {
      response = await fetchImpl(url, { ...options, signal: AbortSignal.timeout(15_000) });
    } catch {
      throw new AuthError(502, "discord_unavailable", "Could not reach Discord. Please try again.");
    }
    const text = await response.text();
    let json = null;
    try { json = text ? JSON.parse(text) : null; } catch { /* non-JSON error body */ }
    return { status: response.status, ok: response.ok, json };
  }

  async function exchangeCode(code, state) {
    if (typeof code !== "string" || !code || code.length > 512 ||
        typeof state !== "string" || !state || state.length > 256) {
      throw new AuthError(400, "invalid_request", "Missing Discord authorization code or state.");
    }
    const time = now();
    prune(time);
    const entry = pending.get(state);
    if (!entry) {
      throw new AuthError(400, "invalid_oauth_state", "Your Discord sign-in expired. Please try again.");
    }
    pending.delete(state);

    const tokenBody = new URLSearchParams({
      client_id: settings.clientId,
      client_secret: settings.clientSecret,
      grant_type: "authorization_code",
      code,
      redirect_uri: settings.redirectUri,
      code_verifier: entry.codeVerifier,
    });
    const tokenReply = await discordRequest(`${DISCORD_API_BASE}/oauth2/token`, {
      method: "POST",
      headers: { "content-type": "application/x-www-form-urlencoded", accept: "application/json" },
      body: tokenBody.toString(),
    });
    const accessToken = tokenReply.ok && typeof tokenReply.json?.access_token === "string"
      ? tokenReply.json.access_token : "";
    if (!accessToken) {
      throw new AuthError(401, "discord_auth_failed", "Discord rejected the sign-in. Please try again.");
    }

    const authHeaders = { authorization: `Bearer ${accessToken}`, accept: "application/json" };
    const userReply = await discordRequest(`${DISCORD_API_BASE}/users/@me`, {
      method: "GET",
      headers: authHeaders,
    });
    const discordId = userReply.ok && typeof userReply.json?.id === "string" ? userReply.json.id : "";
    if (!DISCORD_SNOWFLAKE.test(discordId)) {
      throw new AuthError(502, "discord_unavailable", "Discord returned an invalid user profile.");
    }

    const memberJson = await verifyGuildMember(accessToken);
    const preferredName = sanitizeDisplayName(
      [memberJson.nick, userReply.json.global_name, userReply.json.username],
      discordId,
    );
    const avatarUrl = buildDiscordAvatarUrl(discordId, userReply.json, memberJson, settings.guildId);
    return { discordId, username: preferredName, avatarUrl, accessToken };
  }

  async function verifyGuildMember(accessToken) {
    if (typeof accessToken !== "string" || !accessToken) {
      throw new AuthError(401, "invalid_session", "Your Discord authorization expired. Please sign in again.");
    }
    const memberReply = await discordRequest(
      `${DISCORD_API_BASE}/users/@me/guilds/${settings.guildId}/member`,
      { method: "GET", headers: { authorization: `Bearer ${accessToken}`, accept: "application/json" } },
    );
    if (memberReply.status === 401) {
      throw new AuthError(401, "invalid_session", "Your Discord authorization expired. Please sign in again.");
    }
    if (memberReply.status === 404 || memberReply.status === 403) {
      throw new AuthError(403, "discord_guild_required", "You must be a member of this server's Discord to play.");
    }
    if (!memberReply.ok || !Array.isArray(memberReply.json?.roles)) {
      throw new AuthError(502, "discord_unavailable", "Could not verify your Discord server membership. Please try again.");
    }
    const memberRoles = memberReply.json.roles;
    if (settings.roleIds.length > 0 && !settings.roleIds.some(role => memberRoles.includes(role))) {
      throw new AuthError(403, "discord_role_required", "You don't have access yet. Ask a moderator in the Discord server for the required role.");
    }
    return memberReply.json;
  }

  let bypassRoles = [...settings.queueBypassRoleIds];
  const bypassCache = new Map();
  function setQueueBypassRoleIds(raw) {
    const list = Array.isArray(raw)
      ? raw.map(id => String(id).trim()).filter(Boolean)
      : String(raw ?? "").split(",").map(id => id.trim()).filter(Boolean);
    const unique = [...new Set(list)];
    for (const roleId of unique) {
      if (!DISCORD_SNOWFLAKE.test(roleId)) throw new Error(`[Discord] Invalid role ID in QueueBypassRoleIDs: ${roleId}`);
    }
    bypassRoles = unique;
    bypassCache.clear();
    return [...bypassRoles];
  }
  async function hasQueueBypass(accessToken) {
    if (!bypassRoles.length || typeof accessToken !== "string" || !accessToken) return false;
    const time = now();
    const cached = bypassCache.get(accessToken);
    if (cached && cached.until > time) return cached.allowed;
    try {
      const member = await verifyGuildMember(accessToken);
      const allowed = bypassRoles.some(role => member.roles.includes(role));
      if (bypassCache.size >= 1024) bypassCache.delete(bypassCache.keys().next().value);
      bypassCache.set(accessToken, { allowed, until: time + 30 });
      return allowed;
    } catch {
      return false;
    }
  }

  return Object.freeze({ startFlow, exchangeCode, verifyRole: verifyGuildMember, hasQueueBypass, setQueueBypassRoleIds, get queueBypassRoleIds() { return [...bypassRoles]; }, maxUsernameChanges: settings.maxUsernameChanges });
}
