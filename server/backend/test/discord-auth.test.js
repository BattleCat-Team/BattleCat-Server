import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import https from "node:https";
import { test } from "node:test";
import { createRequire } from "node:module";
import { createAuthService } from "../src/auth/service.js";
import { createBackendServer, listen, close } from "../src/server.js";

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
    });
    assert.equal(valid.mode, "discord");
    assert.deepEqual(valid.discord.roleIds, DISCORD_CONFIG.roleIds);
    assert.equal(valid.backend.discord.guildId, DISCORD_CONFIG.guildId);

    const proxy = loadProxySettings({ AUTH_MODE: "discord", XD_MATCHMAKING_KEY: "0".repeat(64) });
    assert.equal(proxy.authMode, "discord");

    for (const bad of [
      { AUTH_MODE: "discord" },
      { AUTH_MODE: "discord", DISCORD_CLIENT_ID: "123", DISCORD_CLIENT_SECRET: "sec", DISCORD_GUILD_ID: "not-a-snowflake" },
      { AUTH_MODE: "discord", DISCORD_CLIENT_ID: "123", DISCORD_CLIENT_SECRET: "sec", DISCORD_GUILD_ID: DISCORD_CONFIG.guildId, DISCORD_ROLE_IDS: "bad-role" },
      { AUTH_MODE: "discord", DISCORD_CLIENT_ID: "123", DISCORD_CLIENT_SECRET: "sec", DISCORD_GUILD_ID: DISCORD_CONFIG.guildId, DISCORD_REDIRECT_URI: "http://evil.example/cb" },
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

  // Discovery advertises discord mode
  const info = await request("/revival/v1/server");
  assert.equal(info.status, 200);
  assert.deepEqual(info.body.authentication, { mode: "discord", methods: ["session", "discord"], registrationEnabled: false });

  // Open and password auth are refused in discord mode
  assert.equal((await request("/revival/v1/auth/connect", { method: "POST", body: { username: "Guest" } })).status, 403);
  assert.equal((await request("/revival/v1/auth/login", { method: "POST", body: { username: "Alpha", password: "password123" } })).status, 409);

  // Start flow
  const started = await request("/revival/v1/auth/discord/start", { method: "POST", body: {} });
  assert.equal(started.status, 200);
  const authUrl = new URL(started.body.authorizeUrl);
  assert.equal(authUrl.origin, "https://discord.com");
  assert.equal(authUrl.searchParams.get("client_id"), DISCORD_CONFIG.clientId);
  assert.equal(authUrl.searchParams.get("scope"), "identify guilds.members.read");
  assert.equal(authUrl.searchParams.get("state"), started.body.state);
  assert.equal(authUrl.searchParams.get("code_challenge_method"), "S256");

  // Exchange code with valid role
  const signedIn = await request("/revival/v1/auth/discord/exchange", {
    method: "POST",
    body: { code: "oauth-code-1", state: started.body.state },
  });
  assert.equal(signedIn.status, 200);
  assert.equal(signedIn.body.mode, "discord");
  assert.equal(signedIn.body.user.username, "CyberPlayer");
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
