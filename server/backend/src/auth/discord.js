import { createHash, randomBytes } from "node:crypto";

const DISCORD_AUTHORIZE_URL = "https://discord.com/oauth2/authorize";
const DISCORD_API_BASE = "https://discord.com/api/v10";
const DEFAULT_REDIRECT_URI = "http://127.0.0.1:48291/callback";
const STATE_TTL_SECONDS = 300;
const MAX_PENDING_STATES = 4096;
const DISCORD_SNOWFLAKE = /^\d{17,22}$/u;

export function parseDiscordConfig(values = {}) {
  const clientId = String(values.clientId ?? "").trim();
  const clientSecret = String(values.clientSecret ?? "").trim();
  const guildId = String(values.guildId ?? "").trim();
  const redirectUri = String(values.redirectUri ?? DEFAULT_REDIRECT_URI).trim() || DEFAULT_REDIRECT_URI;
  const rawRoles = Array.isArray(values.roleIds)
    ? values.roleIds.map(id => String(id).trim()).filter(Boolean)
    : String(values.roleIds ?? "").split(",").map(id => id.trim()).filter(Boolean);
  const roleIds = Object.freeze([...new Set(rawRoles)]);

  return Object.freeze({ clientId, clientSecret, guildId, roleIds, redirectUri });
}

export function validateDiscordConfig(discord) {
  if (!discord.clientId) throw new Error("[Discord] ClientID is required when Mode=discord");
  if (!discord.clientSecret) throw new Error("[Discord] ClientSecret is required when Mode=discord");
  if (!DISCORD_SNOWFLAKE.test(discord.guildId)) throw new Error("[Discord] GuildID must be a Discord server ID (snowflake)");
  for (const roleId of discord.roleIds) {
    if (!DISCORD_SNOWFLAKE.test(roleId)) throw new Error(`[Discord] Invalid role ID in RoleIDs: ${roleId}`);
  }
  const parsed = URL.canParse(discord.redirectUri) ? new URL(discord.redirectUri) : null;
  const loopback = parsed?.protocol === "http:" && parsed.hostname === "127.0.0.1" && Boolean(parsed.port);
  const secure = parsed?.protocol === "https:";
  if (!parsed || (!loopback && !secure) || parsed.username || parsed.password || parsed.search || parsed.hash) {
    throw new Error("[Discord] RedirectURI must be http://127.0.0.1:<port>/<path> or an HTTPS URL without credentials or query");
  }
  return discord;
}

function base64url(buffer) {
  return buffer.toString("base64url");
}

function sanitizeDisplayName(raw, discordId) {
  const cleaned = typeof raw === "string" && raw.isWellFormed()
    ? raw.normalize("NFC").replace(/\p{Cc}/gu, "").trim()
    : "";
  const base = cleaned || `Discord_${discordId.slice(-6)}`;
  let result = "";
  for (const ch of base) {
    if (Buffer.byteLength(result + ch, "utf8") > 48) break;
    result += ch;
  }
  return result.trim() || `Discord_${discordId.slice(-6)}`;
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

    const memberReply = await discordRequest(
      `${DISCORD_API_BASE}/users/@me/guilds/${settings.guildId}/member`,
      { method: "GET", headers: authHeaders },
    );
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

    const preferredName = sanitizeDisplayName(
      memberReply.json.nick || userReply.json.global_name || userReply.json.username,
      discordId,
    );
    return { discordId, username: preferredName };
  }

  return Object.freeze({ startFlow, exchangeCode });
}
