import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import https from "node:https";
import { test } from "node:test";
import { createRequire } from "node:module";
import { createAuthService } from "../src/auth/service.js";
import { sanitizeDisplayName } from "../src/auth/discord.js";
import { createBackendServer, listen, close } from "../src/server.js";
import { createInventory } from "../src/inventory.js";

const require = createRequire(import.meta.url);
const { loadServerConfig } = require("../../config.cjs");
const { loadSettings: loadProxySettings } = require("../../proxy/src/settings.cjs");
const { createGameAuthority } = require("../src/auth/game-authority.cjs");

const DISCORD_CONFIG = {
  clientId: "123456789012345678",
  clientSecret: "super-secret-client-value",
  guildId: "987654321098765432",
  roleIds: ["111222333444555666", "777888999000111222"],
  redirectUri: "http://127.0.0.1:48291/callback",
};

function mockDiscordFetch({
  tokenStatus = 200,
  tokenBody = { access_token: "discord-access-token" },
  userStatus = 200,
  userBody = { id: "555666777888999000", username: "cyber", global_name: "CyberPlayer" },
  memberStatus = 200,
  memberBody = { roles: ["111222333444555666"], nick: null },
} = {}) {
  const calls = [];
  const fetchImpl = async (url, options) => {
    calls.push({ url: String(url), method: options?.method ?? "GET", body: options?.body, headers: options?.headers });
    const respond = (status, body) => ({
      status,
      ok: status >= 200 && status < 300,
      text: async () => JSON.stringify(body),
    });
    if (String(url).endsWith("/oauth2/token")) return respond(tokenStatus, tokenBody);
    if (String(url).endsWith("/users/@me")) return respond(userStatus, userBody);
    if (String(url).includes("/users/@me/guilds/")) return respond(memberStatus, memberBody);
    throw new Error(`Unexpected Discord fetch URL: ${url}`);
  };
  fetchImpl.calls = calls;
  return fetchImpl;
}

test("server and proxy config validate Mode=discord and [Discord] settings", () => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "battlecat-discord-cfg-"));
  try {
    const valid = loadServerConfig(root, {
      AUTH_MODE: "discord",
      DISCORD_CLIENT_ID: DISCORD_CONFIG.clientId,
      DISCORD_CLIENT_SECRET: DISCORD_CONFIG.clientSecret,
      DISCORD_GUILD_ID: DISCORD_CONFIG.guildId,
      DISCORD_ROLE_IDS: DISCORD_CONFIG.roleIds.join(","),
      DISCORD_REDIRECT_URI: DISCORD_CONFIG.redirectUri,
      DISCORD_MAX_USERNAME_CHANGES: "3",
    });
    assert.equal(valid.mode, "discord");
    assert.deepEqual(valid.discord.roleIds, DISCORD_CONFIG.roleIds);
    assert.equal(valid.backend.discord.guildId, DISCORD_CONFIG.guildId);
    assert.equal(valid.backend.discord.maxUsernameChanges, 3);

    const defaultChanges = loadServerConfig(root, {
      AUTH_MODE: "discord",
      DISCORD_CLIENT_ID: DISCORD_CONFIG.clientId,
      DISCORD_CLIENT_SECRET: DISCORD_CONFIG.clientSecret,
      DISCORD_GUILD_ID: DISCORD_CONFIG.guildId,
    });
    assert.equal(defaultChanges.backend.discord.maxUsernameChanges, 2);

    const proxy = loadProxySettings({ AUTH_MODE: "discord", XD_MATCHMAKING_KEY: "0".repeat(64) });
    assert.equal(proxy.authMode, "discord");

    for (const bad of [
      { AUTH_MODE: "discord" },
      { AUTH_MODE: "discord", DISCORD_CLIENT_ID: "123", DISCORD_CLIENT_SECRET: "sec", DISCORD_GUILD_ID: "not-a-snowflake" },
      { AUTH_MODE: "discord", DISCORD_CLIENT_ID: "123", DISCORD_CLIENT_SECRET: "sec", DISCORD_GUILD_ID: DISCORD_CONFIG.guildId, DISCORD_ROLE_IDS: "bad-role" },
      { AUTH_MODE: "discord", DISCORD_CLIENT_ID: "123", DISCORD_CLIENT_SECRET: "sec", DISCORD_GUILD_ID: DISCORD_CONFIG.guildId, DISCORD_REDIRECT_URI: "http://evil.example/cb" },
      { AUTH_MODE: "discord", DISCORD_CLIENT_ID: "123", DISCORD_CLIENT_SECRET: "sec", DISCORD_GUILD_ID: DISCORD_CONFIG.guildId, DISCORD_MAX_USERNAME_CHANGES: "-1" },
      { AUTH_MODE: "discord", DISCORD_CLIENT_ID: "123", DISCORD_CLIENT_SECRET: "sec", DISCORD_GUILD_ID: DISCORD_CONFIG.guildId, DISCORD_MAX_USERNAME_CHANGES: "101" },
    ]) {
      assert.throws(() => loadServerConfig(root, bad));
    }
  } finally {
    fs.rmSync(root, { recursive: true, force: true });
  }
});

test("discord OAuth flow verifies guild role, issues sessions and game tickets, and enforces bans and replay", async t => {
  const directory = fs.mkdtempSync(path.join(os.tmpdir(), "battlecat-discord-auth-"));
  let time = 1_800_000_000;
  let currentFetch = mockDiscordFetch();
  const auth = createAuthService({
    directory,
    mode: "discord",
    discord: DISCORD_CONFIG,
    discordFetch: (...args) => currentFetch(...args),
    now: () => time,
  });
  const server = createBackendServer({
    config: { useTls: false, maxBodyBytes: 1_048_576, responseLatencyMs: 0, discoveryMode: false, logRequestBodies: false, logResponseBodies: false, authMode: "discord", collisionImprovements: true },
    logger: { info() {}, warn() {}, error() {} },
    auth,
  });
  const address = await listen(server, { host: "127.0.0.1", port: 0 });
  const authority = createGameAuthority(directory, () => time);
  t.after(async () => {
    authority.close();
    await close(server);
    await auth.close();
    fs.rmSync(directory, { recursive: true, force: true });
  });

  const request = async (urlPath, { method = "GET", body, token, headers = {} } = {}) => {
    const res = await fetch(`http://127.0.0.1:${address.port}${urlPath}`, {
      method,
      headers: {
        ...(body !== undefined ? { "content-type": "application/json" } : {}),
        ...(token ? { authorization: `Bearer ${token}` } : {}),
        ...headers,
      },
      body: body !== undefined ? JSON.stringify(body) : undefined,
    });
    const text = await res.text();
    return { status: res.status, body: text ? JSON.parse(text) : null };
  };

  const info = await request("/revival/v1/server");
  assert.equal(info.status, 200);
  assert.deepEqual(info.body.authentication, { mode: "discord", methods: ["session", "discord"], registrationEnabled: false });

  // Open and password auth are refused in discord mode
  assert.equal((await request("/revival/v1/auth/connect", { method: "POST", body: { username: "Guest" } })).status, 403);
  assert.equal((await request("/revival/v1/auth/login", { method: "POST", body: { username: "Alpha", password: "password123" } })).status, 409);

  const started = await request("/revival/v1/auth/discord/start", { method: "POST", body: {} });
  assert.equal(started.status, 200);
  const authUrl = new URL(started.body.authorizeUrl);
  assert.equal(authUrl.origin, "https://discord.com");
  assert.equal(authUrl.searchParams.get("client_id"), DISCORD_CONFIG.clientId);
  assert.equal(authUrl.searchParams.get("scope"), "identify guilds.members.read");
  assert.equal(authUrl.searchParams.get("state"), started.body.state);
  assert.equal(authUrl.searchParams.get("code_challenge_method"), "S256");

  const signedIn = await request("/revival/v1/auth/discord/exchange", {
    method: "POST",
    body: { code: "oauth-code-1", state: started.body.state },
  });
  assert.equal(signedIn.status, 200);
  assert.equal(signedIn.body.mode, "discord");
  assert.equal(signedIn.body.user.username, "CyberPlayer");
  assert.equal(createInventory(auth, { unlocks: [] }).players()[0].discordId, "555666777888999000");
  assert.equal(currentFetch.calls.length, 3);
  assert.match(currentFetch.calls[0].body, /code_verifier=/);

  // Replaying the same state is rejected
  const replay = await request("/revival/v1/auth/discord/exchange", {
    method: "POST",
    body: { code: "oauth-code-1", state: started.body.state },
  });
  assert.equal(replay.status, 400);
  assert.equal(replay.body.error, "invalid_oauth_state");

  // Session works for game ticket & proxy game-authority verification
  const bootstrap = await request("/revival/v1/auth/bootstrap-ticket", {
    method: "POST",
    token: signedIn.body.accessToken,
    body: {},
  });
  assert.equal(bootstrap.status, 200);
  const gameSession = await request("/v3/profiles/sessions", {
    method: "POST",
    headers: { authorization: `uplaypc_v1 t=${bootstrap.body.ticket}`, "ubi-appbuildid": "main_1963" },
    body: {},
  });
  assert.equal(gameSession.status, 200);
  const verified = authority.verify(gameSession.body.ticket);
  assert.equal(verified?.sub, signedIn.body.user.id);
  assert.equal(verified?.mode, "discord");

  // Second login by same Discord user keeps the same BattleCat account ID
  const started2 = await request("/revival/v1/auth/discord/start", { method: "POST", body: {} });
  const signedIn2 = await request("/revival/v1/auth/discord/exchange", {
    method: "POST",
    body: { code: "oauth-code-2", state: started2.body.state },
  });
  assert.equal(signedIn2.status, 200);
  assert.equal(signedIn2.body.user.id, signedIn.body.user.id);

  // Missing required role is rejected with 403 discord_role_required
  currentFetch = mockDiscordFetch({ memberBody: { roles: ["999999999999999999"], nick: null } });
  const startedNoRole = await request("/revival/v1/auth/discord/start", { method: "POST", body: {} });
  const noRole = await request("/revival/v1/auth/discord/exchange", {
    method: "POST",
    body: { code: "oauth-code-3", state: startedNoRole.body.state },
  });
  assert.equal(noRole.status, 403);
  assert.equal(noRole.body.error, "discord_role_required");

  // Not in Discord guild is rejected with 403 discord_guild_required
  currentFetch = mockDiscordFetch({ memberStatus: 404, memberBody: { message: "Unknown Guild" } });
  const startedNoGuild = await request("/revival/v1/auth/discord/start", { method: "POST", body: {} });
  const noGuild = await request("/revival/v1/auth/discord/exchange", {
    method: "POST",
    body: { code: "oauth-code-4", state: startedNoGuild.body.state },
  });
  assert.equal(noGuild.status, 403);
  assert.equal(noGuild.body.error, "discord_guild_required");

  // Banned Discord user cannot log back in
  auth.setAccountBanned(signedIn.body.user.id, true);
  currentFetch = mockDiscordFetch();
  const startedBanned = await request("/revival/v1/auth/discord/start", { method: "POST", body: {} });
  const banned = await request("/revival/v1/auth/discord/exchange", {
    method: "POST",
    body: { code: "oauth-code-5", state: startedBanned.body.state },
  });
  assert.equal(banned.status, 403);
  assert.equal(banned.body.error, "account_unavailable");
});

test("discord accounts keep avatar URLs, enforce max username changes, and block roleless renames", async t => {
  const directory = fs.mkdtempSync(path.join(os.tmpdir(), "battlecat-discord-rename-"));
  let time = 1_800_000_000;
  let currentFetch = mockDiscordFetch({
    userBody: { id: "555666777888999001", username: "alpha_disc", global_name: "AlphaDiscord", avatar: "hash_global_123" },
    memberBody: { roles: ["111222333444555666"], nick: null, avatar: null },
  });
  const auth = createAuthService({
    directory,
    mode: "discord",
    discord: { ...DISCORD_CONFIG, maxUsernameChanges: 2 },
    discordFetch: (...args) => currentFetch(...args),
    now: () => time,
  });
  const server = createBackendServer({
    config: { useTls: false, maxBodyBytes: 1_048_576, responseLatencyMs: 0, discoveryMode: false, logRequestBodies: false, logResponseBodies: false, authMode: "discord", collisionImprovements: true },
    logger: { info() {}, warn() {}, error() {} },
    auth,
  });
  const address = await listen(server, { host: "127.0.0.1", port: 0 });
  t.after(async () => {
    await close(server);
    await auth.close();
    fs.rmSync(directory, { recursive: true, force: true });
  });

  const request = async (urlPath, { method = "GET", body, token, headers = {} } = {}) => {
    const res = await fetch(`http://127.0.0.1:${address.port}${urlPath}`, {
      method,
      headers: {
        ...(body !== undefined ? { "content-type": "application/json" } : {}),
        ...(token ? { authorization: `Bearer ${token}` } : {}),
        ...headers,
      },
      body: body !== undefined ? JSON.stringify(body) : undefined,
    });
    const text = await res.text();
    return { status: res.status, body: text ? JSON.parse(text) : null };
  };

  const signInDiscord = async (code) => {
    const started = await request("/revival/v1/auth/discord/start", { method: "POST", body: {} });
    assert.equal(started.status, 200);
    return request("/revival/v1/auth/discord/exchange", { method: "POST", body: { code, state: started.body.state } });
  };

  // Account without the required role gets no account, no name, and cannot change username
  currentFetch = mockDiscordFetch({
    userBody: { id: "555666777888999999", username: "outsider", global_name: "Outsider", avatar: "outsider_hash" },
    memberBody: { roles: ["999999999999999999"], nick: null },
  });
  const denied = await signInDiscord("code-no-role");
  assert.equal(denied.status, 403);
  assert.equal(denied.body.error, "discord_role_required");
  assert.equal(auth.listAccounts().length, 0);

  // Unauthenticated rename is rejected
  assert.equal((await request("/revival/v1/auth/username", { method: "PUT", body: { username: "NewName" } })).status, 401);

  currentFetch = mockDiscordFetch({
    userBody: { id: "555666777888999001", username: "alpha_disc", global_name: "AlphaDiscord", avatar: "hash_global_123" },
    memberBody: { roles: ["111222333444555666"], nick: null, avatar: null },
  });
  const user1 = await signInDiscord("code-u1");
  assert.equal(user1.status, 200);
  assert.equal(user1.body.user.username, "AlphaDiscord");
  assert.equal(
    user1.body.user.avatarUrl,
    "https://cdn.discordapp.com/avatars/555666777888999001/hash_global_123.png?size=256",
  );
  assert.deepEqual(user1.body.usernameChanges, { used: 0, max: 2, remaining: 2 });

  // Session reports avatarUrl and usernameChanges
  const sess1 = await request("/revival/v1/auth/session", { token: user1.body.accessToken });
  assert.equal(sess1.status, 200);
  assert.equal(sess1.body.user.avatarUrl, user1.body.user.avatarUrl);
  assert.deepEqual(sess1.body.usernameChanges, { used: 0, max: 2, remaining: 2 });

  // Sign in user 2 with guild avatar (overrides user avatar) so we can test uniqueness
  currentFetch = mockDiscordFetch({
    userBody: { id: "555666777888999002", username: "beta_disc", global_name: "BetaTaken", avatar: "beta_global" },
    memberBody: { roles: ["777888999000111222"], nick: null, avatar: "beta_guild_av" },
  });
  const user2 = await signInDiscord("code-u2");
  assert.equal(user2.status, 200);
  assert.equal(
    user2.body.user.avatarUrl,
    `https://cdn.discordapp.com/guilds/${DISCORD_CONFIG.guildId}/users/555666777888999002/avatars/beta_guild_av.png?size=256`,
  );

  // Switch mock back to user 1 with valid role for rename checks
  currentFetch = mockDiscordFetch({
    userBody: { id: "555666777888999001", username: "alpha_disc", global_name: "AlphaDiscord", avatar: "hash_global_456" },
    memberBody: { roles: ["111222333444555666"], nick: null, avatar: null },
  });

  // Invalid format and unchanged name do not consume changes
  const badFormat = await request("/revival/v1/auth/username", {
    method: "PUT",
    token: user1.body.accessToken,
    body: { username: "ab" },
  });
  assert.equal(badFormat.status, 400);
  assert.equal(badFormat.body.error, "invalid_username");

  // A blocked name does not consume a change
  const slur = await request("/revival/v1/auth/username", {
    method: "PUT",
    token: user1.body.accessToken,
    body: { username: "xX_N1gg3r_Xx" },
  });
  assert.equal(slur.status, 400);
  assert.equal(slur.body.error, "invalid_username");

  const unchanged = await request("/revival/v1/auth/username", {
    method: "PUT",
    token: user1.body.accessToken,
    body: { username: "AlphaDiscord" },
  });
  assert.equal(unchanged.status, 400);
  assert.equal(unchanged.body.error, "username_unchanged");

  // Duplicate username does not consume a change
  const taken = await request("/revival/v1/auth/username", {
    method: "PUT",
    token: user1.body.accessToken,
    body: { username: "betataken" },
  });
  assert.equal(taken.status, 409);
  assert.equal(taken.body.error, "username_unavailable");

  // First valid rename
  const rename1 = await request("/revival/v1/auth/username", {
    method: "PUT",
    token: user1.body.accessToken,
    body: { username: "BattleCatOne" },
  });
  assert.equal(rename1.status, 200);
  assert.equal(rename1.body.user.username, "BattleCatOne");
  assert.deepEqual(rename1.body.usernameChanges, { used: 1, max: 2, remaining: 1 });

  // Re-login via Discord preserves custom BattleCat username and updates avatar URL
  const relogin = await signInDiscord("code-u1-relogin");
  assert.equal(relogin.status, 200);
  assert.equal(relogin.body.user.username, "BattleCatOne");
  assert.equal(
    relogin.body.user.avatarUrl,
    "https://cdn.discordapp.com/avatars/555666777888999001/hash_global_456.png?size=256",
  );
  assert.deepEqual(relogin.body.usernameChanges, { used: 1, max: 2, remaining: 1 });

  // Second valid rename reaches limit
  const rename2 = await request("/revival/v1/auth/username", {
    method: "PUT",
    token: relogin.body.accessToken,
    body: { username: "BattleCatTwo" },
  });
  assert.equal(rename2.status, 200);
  assert.equal(rename2.body.user.username, "BattleCatTwo");
  assert.deepEqual(rename2.body.usernameChanges, { used: 2, max: 2, remaining: 0 });

  // Third rename is rejected
  const rename3 = await request("/revival/v1/auth/username", {
    method: "PUT",
    token: relogin.body.accessToken,
    body: { username: "BattleCatThree" },
  });
  assert.equal(rename3.status, 403);
  assert.equal(rename3.body.error, "username_change_limit");

  // User 2 loses their Discord role -> rename is refused and session is revoked
  currentFetch = mockDiscordFetch({
    userBody: { id: "555666777888999002", username: "beta_disc", global_name: "BetaTaken", avatar: null },
    memberBody: { roles: [], nick: null },
  });
  const lostRole = await request("/revival/v1/auth/username", {
    method: "PUT",
    token: user2.body.accessToken,
    body: { username: "BetaNewName" },
  });
  assert.equal(lostRole.status, 403);
  assert.equal(lostRole.body.error, "discord_role_required");
  assert.equal(auth.findAccount(user2.body.user.id).username, "BetaTaken");
  assert.equal((await request("/revival/v1/auth/session", { token: user2.body.accessToken })).status, 401);

  // User with no custom Discord avatar gets a default Discord embed avatar URL
  currentFetch = mockDiscordFetch({
    userBody: { id: "555666777888999003", username: "gamma_disc", global_name: "GammaUser", discriminator: "0", avatar: null },
    memberBody: { roles: ["111222333444555666"], nick: null, avatar: null },
  });
  const user3 = await signInDiscord("code-u3");
  assert.equal(user3.status, 200);
  assert.match(user3.body.user.avatarUrl, /^https:\/\/cdn\.discordapp\.com\/embed\/avatars\/[0-5]\.png$/);
});

test("discord display names are sanitized to BattleCat username rules", () => {
  const id = "555666777888999123";
  const valid = /^[A-Za-z0-9][A-Za-z0-9_.-]{2,23}$/u;
  assert.equal(sanitizeDisplayName("Cyber Altra", id), "Cyber_Altra");
  assert.equal(sanitizeDisplayName("✨ Café  Player!!", id), "Cafe_Player");
  assert.equal(sanitizeDisplayName(["🔥🔥🔥", "  ", "cyber.dev"], id), "cyber.dev");
  assert.equal(sanitizeDisplayName(["🔥🔥🔥", "ab"], id), "Discord_999123");
  assert.equal(sanitizeDisplayName(["N1gga", "cyber.dev"], id), "cyber.dev");
  assert.equal(sanitizeDisplayName(["N1gga"], id), "Discord_999123");
  const longName = sanitizeDisplayName("VeryLongDiscordDisplayNameWithExtraCharacters", id);
  assert.equal(longName.length, 24);
  assert.match(longName, valid);
  for (const sample of ["Cyber Altra", "___foo---", "123", "!!!", "日本語"]) {
    assert.match(sanitizeDisplayName(sample, id), valid);
  }
});
