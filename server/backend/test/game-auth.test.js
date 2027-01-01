import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { test } from "node:test";
import { createAuthService } from "../src/auth/service.js";
import { gameToken, gameSessionResponse } from "../src/auth/game-routes.js";
import authorityModule from "../src/auth/game-authority.cjs";
import tickets from "../src/auth/tickets.cjs";
import proxyWire from "../../proxy/src/wire.cjs";
import proxyAuthService from "../../proxy/src/services/auth.cjs";
import proxyProfile from "../../proxy/src/services/profile.cjs";

const proxyAuth = { ...proxyWire, ...proxyAuthService };
const proxyKey = Buffer.alloc(32, 1);

function fixture(t) {
  const directory = fs.mkdtempSync(path.join(os.tmpdir(), "revival game identity & "));
  let now = Math.floor(Date.now() / 1000);
  let auth = createAuthService({ directory, mode: "open", now: () => now });
  const authority = authorityModule.createGameAuthority(directory, () => now);
  t.after(async () => { authority.close(); await auth.close(); fs.rmSync(directory, { recursive: true, force: true }); });
  return { get auth() { return auth; }, authority, advance(seconds) { now += seconds; },
    async restart(mode = "open", allowedBuilds = "all") { await auth.close(); auth = createAuthService({ directory, mode, allowedBuilds, now: () => now }); } };
}

function loginPacket(ticket) {
  return Buffer.concat([proxyAuth.string(ticket), Buffer.alloc(9, 1), proxyAuth.varint(1),
    proxyAuth.string("en-US"), proxyAuth.string("en"), proxyAuth.string("US")]);
}

test("SDK authentication schemes are case-insensitive and preserve ticket bytes", t => {
  const f = fixture(t);
  const session = f.auth.connect("Friend", "test");
  const ticket = f.auth.issueBootstrapTicket(session.accessToken).ticket;
  for (const scheme of ["uplaypc_v1", "UplayPc_v1", "UPLAYPC_V1"]) {
    const headers = { authorization: `${scheme} t=${ticket}`, "ubi-appbuildid": "s02_65" };
    assert.equal(gameToken(headers), ticket);
    const result = gameSessionResponse(f.auth, "POST", headers, "127.0.0.1");
    assert.equal(result.status, 200);
    for (const refreshScheme of ["ubi_v1", "Ubi_v1", "UBI_V1"]) {
      const refresh = gameSessionResponse(f.auth, "GET", {
        authorization: `${refreshScheme} t=${result.body.ticket}`,
      }, "127.0.0.1");
      assert.equal(refresh.body.userId, session.user.id);
    }
  }
  for (const value of [`Bearer ${ticket}`, `other_v1 t=${ticket}`, `uplaypc_v1 t="${ticket}"`,
    `uplaypc_v1 t=${ticket},extra`, `uplaypc_v1 t=${ticket}\n`]) {
    assert.throws(() => gameToken({ authorization: value }), error => error.status === 401);
  }
  assert.throws(() => gameSessionResponse(f.auth, "POST", {
    authorization: `uplaypc_v1 t=${ticket.toLowerCase()}`, "ubi-appbuildid": "s02_65",
  }, "127.0.0.1"), error => error.status === 401);
});

test("a launcher profile supplies both client builds with verified SDK and native identities", async t => {
  const f = fixture(t);
  const connected = f.auth.connect('Friend "one" ä', "test");
  const bootstrap = f.auth.issueBootstrapTicket(connected.accessToken).ticket;
  assert.equal(f.authority.verify(bootstrap), null);
  for (const build of ["main_1963", "s02_65"]) {
    const result = gameSessionResponse(f.auth, "POST", { authorization: `UplayPc_v1 t=${bootstrap}`, "ubi-appbuildid": build }, "192.0.2.55");
    assert.equal(result.body.userId, connected.user.id);
    assert.equal(result.body.profileId, connected.user.id);
    assert.equal(result.body.nameOnPlatform, connected.user.username);
    assert.equal(result.body.clientIp, "192.0.2.55");
    assert.match(result.body.expiration, /\.\d{7}Z$/u);
    const claims = f.authority.verify(result.body.ticket);
    assert.equal(claims.userId, connected.user.id);
    assert.equal(claims.sessionId, connected.sessionId);
    assert.equal(claims.appBuildId, build);
    assert.equal(tickets.verifyTicket(result.body.ticket, f.auth.publicKey, "revival-api"), null);
    assert.equal(tickets.verifyTicket(result.body.ticket, f.auth.publicKey, "revival-upc"), null);
    const login = proxyAuth.parseLogin(loginPacket(result.body.ticket), f.authority.verify);
    assert.equal(login.claims.nameOnPlatform, connected.user.username);
    const refreshed = gameSessionResponse(f.auth, "GET", { authorization: `Ubi_v1 t=${result.body.ticket}` }, "192.0.2.55");
    assert.equal(refreshed.body.sessionId, connected.sessionId);
    assert.equal(f.authority.verify(refreshed.body.ticket).sub, connected.user.id);
  }
});

test("each game start opens its own game session, which GET and PUT keep", t => {
  const f = fixture(t);
  const connected = f.auth.connect("Friend", "test");
  const gameSession = ticket => JSON.parse(Buffer.from(ticket.split(".")[1], "base64url")).gameSessionId;
  const start = () => gameSessionResponse(f.auth, "POST", {
    authorization: `UplayPc_v1 t=${f.auth.issueBootstrapTicket(connected.accessToken).ticket}`, "ubi-appbuildid": "s02_65",
  }, "127.0.0.1").body.ticket;
  const first = start();
  const headers = { authorization: `Ubi_v1 t=${first}`, "ubi-appbuildid": "s02_65" };
  assert.equal(typeof gameSession(first), "string");
  assert.equal(gameSession(gameSessionResponse(f.auth, "PUT", headers, "127.0.0.1").body.ticket), gameSession(first));
  assert.equal(gameSession(gameSessionResponse(f.auth, "GET", headers, "127.0.0.1").body.ticket), gameSession(first));
  assert.notEqual(gameSession(start()), gameSession(first));
});

test("PUT extends a game session that would otherwise end with its launcher session", t => {
  const f = fixture(t);
  const connected = f.auth.connect("Friend", "test");
  const bootstrap = f.auth.issueBootstrapTicket(connected.accessToken).ticket;
  const login = gameSessionResponse(f.auth, "POST", { authorization: `UplayPc_v1 t=${bootstrap}`, "ubi-appbuildid": "s02_65" }, "127.0.0.1");
  const headers = { authorization: `Ubi_v1 t=${login.body.ticket}`, "ubi-appbuildid": "s02_65" };
  // Live: the SDK refreshed with PUT shortly before the day-long session ended.
  f.advance(86400 - 60);
  const refreshed = gameSessionResponse(f.auth, "PUT", headers, "127.0.0.1");
  assert.equal(refreshed.status, 200);
  assert.equal(refreshed.body.sessionId, connected.sessionId);
  assert.ok(Date.parse(refreshed.body.expiration) > Date.parse(login.body.expiration));
  f.advance(120);
  // The old ticket ended with the old session end; the refreshed one keeps working.
  assert.throws(() => gameSessionResponse(f.auth, "GET", headers, "127.0.0.1"), error => error.status === 401);
  const next = { authorization: `Ubi_v1 t=${refreshed.body.ticket}`, "ubi-appbuildid": "s02_65" };
  assert.equal(gameSessionResponse(f.auth, "GET", next, "127.0.0.1").status, 200);
  // A bootstrap ticket cannot extend a session, and nothing extends a session that ended.
  assert.throws(() => gameSessionResponse(f.auth, "PUT", { authorization: `UplayPc_v1 t=${bootstrap}` }, "127.0.0.1"),
    error => error.status === 401);
  f.advance(86400);
  assert.throws(() => gameSessionResponse(f.auth, "PUT", next, "127.0.0.1"), error => error.status === 401);
});

test("proxy rejects unsigned, tampered, cross-server and wrong-audience tickets", async t => {
  const f = fixture(t), other = fixture(t);
  const session = f.auth.connect("Friend", "test");
  const bootstrap = f.auth.issueBootstrapTicket(session.accessToken).ticket;
  const game = f.auth.gameSession(bootstrap, "main_1963").ticket;
  const parts = game.split('.');
  const forged = JSON.parse(Buffer.from(parts[1], 'base64url'));
  forged.nameOnPlatform = "Admin";
  const modified = `${parts[0]}.${Buffer.from(JSON.stringify(forged)).toString('base64url')}.${parts[2]}`;
  for (const invalid of [bootstrap, session.accessToken, modified, `${parts[0]}.${parts[1]}.fake`]) {
    assert.equal(f.authority.verify(invalid), null);
    assert.throws(() => proxyAuth.parseLogin(loginPacket(invalid), f.authority.verify));
  }
  assert.equal(other.authority.verify(game), null);
  assert.throws(() => f.auth.gameSession(game, "main_1963"), error => error.status === 401);
  assert.throws(() => f.auth.gameSession(bootstrap, "unknown"), error => error.code === "unsupported_build");
  assert.throws(() => gameSessionResponse(f.auth, "POST", {}, "127.0.0.1"), error => error.status === 401);
});

test("the proxy admits a protected account's game ticket in accounts mode", async t => {
  const f = fixture(t);
  await f.restart("accounts");
  const password = "a long enough password";
  await f.auth.register("Alpha", password, "register-ip");
  const session = await f.auth.login("Alpha", password, "login-ip");
  const game = f.auth.gameSession(f.auth.issueBootstrapTicket(session.accessToken).ticket, "main_1963").ticket;
  const login = proxyAuth.parseLogin(loginPacket(game), f.authority.verify);
  assert.equal(login.claims.nameOnPlatform, "Alpha");
});

test("logout invalidates existing native grants and already authenticated profile channels", async t => {
  const f = fixture(t);
  const session = f.auth.connect("Friend", "test");
  const game = f.auth.gameSession(f.auth.issueBootstrapTicket(session.accessToken).ticket, "s02_65").ticket;
  const login = proxyAuth.parseLogin(loginPacket(game), f.authority.verify);
  const grants = new Map();
  proxyAuth.authResponse(login, grants, proxyKey, 32, f.authority.verify);
  const [token, grant] = grants.entries().next().value;
  const hello = Buffer.concat([proxyAuth.string(token), proxyAuth.varint(3600), Buffer.alloc(3)]);
  const channel = {};
  proxyProfile.handleProfile(0, hello, channel, grants);
  assert.ok(grant.expires > Date.now());
  f.auth.logout(session.accessToken);
  assert.equal(f.authority.verify(game), null);
  assert.equal(grant.expires, 0);
  assert.throws(() => proxyProfile.handleProfile(0, hello, {}, grants));
  assert.throws(() => proxyProfile.handleProfile(1, Buffer.alloc(2), channel, grants));
});

test("the proxy sees a chat ban at once and until it ends", t => {
  const f = fixture(t);
  const { id } = f.auth.connect("Friend", "test").user;
  assert.equal(f.authority.chatBannedUntil(id), 0);
  const until = f.auth.chatBan(id, 1);
  assert.equal(f.authority.chatBannedUntil(id), until);
  f.advance(3601);
  assert.equal(f.authority.chatBannedUntil(id), 0);
});

test("bans, expiry and access-mode changes invalidate native and SDK sessions", async t => {
  const f = fixture(t);
  const session = f.auth.connect("Friend", "test");
  const bootstrap = f.auth.issueBootstrapTicket(session.accessToken).ticket;
  const game = f.auth.gameSession(bootstrap, "main_1963").ticket;
  f.auth.setAccountBanned(session.user.id, true);
  assert.equal(f.authority.verify(game), null);
  f.auth.setAccountBanned(session.user.id, false);
  assert.equal(f.authority.verify(game), null);
  const next = f.auth.connect("Friend", "test");
  const nextGame = f.auth.gameSession(f.auth.issueBootstrapTicket(next.accessToken).ticket, "main_1963").ticket;
  await f.restart("accounts");
  assert.equal(f.authority.verify(nextGame), null);
  await f.restart("open");
  assert.equal(f.authority.verify(nextGame), null);
  const fresh = f.auth.connect("Friend", "test");
  assert.equal(fresh.user.id, session.user.id);
  const finalTicket = f.auth.gameSession(f.auth.issueBootstrapTicket(fresh.accessToken).ticket, "main_1963").ticket;
  f.advance(86401);
  assert.equal(f.authority.verify(finalTicket), null);
});

test("a short bootstrap ticket cannot be reused after it expires", t => {
  const f = fixture(t), session = f.auth.connect("Friend", "test");
  const bootstrap = f.auth.issueBootstrapTicket(session.accessToken).ticket;
  f.advance(601);
  assert.throws(() => f.auth.gameSession(bootstrap, "main_1963"), error => error.status === 401);
});

test("exact build restrictions apply to SDK sessions and existing native grants without deleting profiles", async t => {
  const f = fixture(t), session = f.auth.connect("Friend", "test");
  const bootstrap = f.auth.issueBootstrapTicket(session.accessToken).ticket;
  const season3 = f.auth.gameSession(bootstrap, "main_1963").ticket;
  const season2 = f.auth.gameSession(bootstrap, "s02_65").ticket;
  const grants = new Map();
  const login = proxyAuth.parseLogin(loginPacket(season3), f.authority.verify);
  proxyAuth.authResponse(login, grants, proxyKey, 32, f.authority.verify);
  const grant = grants.values().next().value;
  assert.ok(grant.expires > Date.now());
  await f.restart("open", "s02_65");
  assert.deepEqual(f.auth.info().allowedBuilds, ["s02_65"]);
  assert.equal(f.authority.verify(season3), null);
  assert.equal(grant.expires, 0);
  assert.equal(f.authority.verify(season2).appBuildId, "s02_65");
  assert.equal(f.auth.session(session.accessToken).user.id, session.user.id);
  const blocked = error => error.status === 403 && error.code === "build_not_allowed";
  assert.throws(() => f.auth.gameIdentity(season3), blocked);
  assert.throws(() => f.auth.gameSession(season3, "main_1963", false), blocked);
  assert.throws(() => f.auth.issueGameTicket(session.accessToken, "main_1963"), blocked);
  assert.throws(() => gameSessionResponse(f.auth, "POST", {
    authorization: `uplaypc_v1 t=${bootstrap}`, "ubi-appbuildid": "main_1963",
  }, "127.0.0.1"), blocked);
  assert.equal(f.auth.gameSession(bootstrap, "s02_65").user.id, session.user.id);
  await f.restart();
  assert.equal(f.auth.gameIdentity(season3).userId, session.user.id);
});
