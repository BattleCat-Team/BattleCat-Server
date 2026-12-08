import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { test } from "node:test";
import { createGameAuthority } from "../src/auth/game-authority.cjs";
import { createAuthService } from "../src/auth/service.js";
import { openAccountStore } from "../src/auth/store.js";
import { createLogger } from "../src/logger.js";
import { createPartyService } from "../src/parties.js";
import { close, createBackendServer, listen } from "../src/server.js";
import { connectUserId } from "../src/social.js";
import ubi from "../src/ubi.cjs";

const SEASON_3 = "main_1963", SEASON_2 = "s02_65";

async function setup(t, mode = "open") {
  const directory = fs.mkdtempSync(path.join(os.tmpdir(), "battlecat-social-"));
  let time = Date.now();
  const transitions = [];
  const auth = createAuthService({ directory, mode, now: () => Math.floor(time / 1000),
    presenceChanged: (id, online) => transitions.push({ id, online }) });
  const authority = createGameAuthority(directory, () => Math.floor(time / 1000));
  const parties = createPartyService({ auth, now: () => time, localPartyId: "11111111-1111-1111-1111-111111111111" });
  const logger = createLogger({ consoleOutput: false });
  const config = { host: "127.0.0.1", port: 0, maxBodyBytes: 8192, newsFile: path.join(directory, "news.json") };
  const server = createBackendServer({ config, logger, auth, partyService: parties });
  const { port } = await listen(server, config);
  t.after(async () => {
    await close(server);
    await auth.close();
    authority.close();
    await logger.close();
    fs.rmSync(directory, { recursive: true, force: true });
  });
  async function request(target, { token, native, body, method = body === undefined ? "GET" : "POST", headers = {} } = {}) {
    const response = await fetch(`http://127.0.0.1:${port}${target}`, { method, headers: {
      ...(token ? { authorization: `${native ? "Ubi_v1 t=" : "Bearer "}${token}` } : {}),
      ...(body === undefined ? {} : { "content-type": "application/json" }), ...headers,
    }, body: body === undefined ? undefined : JSON.stringify(body) });
    const text = await response.text();
    return { status: response.status, etag: response.headers.get("etag"), data: text ? JSON.parse(text) : null };
  }
  const partyPath = `/v1/spaces/${ubi.SPACE_ID}/parties`;
  async function player(name, build = SEASON_3) {
    const password = "test-password-123!";
    if (mode === "accounts") await auth.register(name, password, "test");
    const login = mode === "open" ? auth.connect(name, "test") : await auth.login(name, password, "test");
    const ticket = auth.gameSession(auth.issueGameTicket(login.accessToken, build).ticket, build).ticket;
    const native = (target, options) => request(target, { ...options, token: ticket, native: true });
    const createParty = () => native(partyPath, { body: { obj: { ownerPlatformId: `Uplay:${login.user.id}` } } });
    const start = () => auth.checkGameSession(login.sessionId, login.user.id, build);
    start();
    const snapshot = (headers) => request(`/revival/v1/social/snapshot?build=${build}`, { token: login.accessToken, headers });
    const action = (resource, operation, id) => request(`/revival/v1/social/${resource}/${operation}?build=${build}`, {
      token: login.accessToken, body: id ? { id } : {},
    });
    return { id: login.user.id, name, token: login.accessToken, native, createParty, start, snapshot, action };
  }
  return { player, request, authority, directory, transitions, prune: auth.pruneGamePresence, advance(ms) { time += ms; } };
}

for (const mode of ["open", "accounts"]) test(`${mode}: friend requests are private, directional and durable`, async t => {
  const f = await setup(t, mode);
  const a = await f.player("Alpha"), b = await f.player("Beta"), c = await f.player("Betsy");
  assert.equal((await f.request("/revival/v1/social/snapshot")).status, 401);
  const search = await f.request("/revival/v1/social/search?q=be", { token: a.token });
  assert.deepEqual(search.data.players.map(p => p.username), ["Beta", "Betsy"]);
  assert.equal((await f.request(`/v3/profiles?profileId=${b.id}`)).status, 401);
  assert.equal((await a.native("/v3/profiles?userId=invalid")).status, 400);
  const nativeProfile = { profileId: b.id, userId: b.id, platformType: "uplay", idOnPlatform: b.id, nameOnPlatform: b.name };
  for (const selector of ["profileId", "userId"]) {
    const lookup = await a.native(`/v3/profiles?${selector}=${b.id.toUpperCase()},${b.id}`);
    assert.equal(lookup.status, 200);
    assert.deepEqual(lookup.data, { profiles: [nativeProfile] });
  }
  const empty = await a.snapshot();
  assert.equal((await a.snapshot({ "if-none-match": empty.etag })).status, 304);
  assert.equal((await a.action("friends", "send", b.id)).status, 204);
  const statuses = player => player.native(`/v1/users/onlineStatuses?userIds=${a.id},${b.id},${c.id}`);
  const status = (player, onlineStatus) => ({ userId: player.id, onlineStatus });
  const presence = async player => {
    const response = await statuses(player);
    assert.equal(response.status, 200);
    return response.data.onlineStatuses.map(({ userId, onlineStatus, manuallySet, connections }) => {
      assert.equal(manuallySet, false);
      if (onlineStatus === "online") {
        assert.deepEqual(connections.map(connection => [connection.applicationId, connection.connectionProfileId,
          connection.stagingSpaceId]), [[ubi.APP_ID, userId, ubi.SPACE_ID]]);
      } else assert.deepEqual(connections, []);
      return { userId, onlineStatus };
    });
  };
  assert.deepEqual(await presence(a), [status(a, "online")]);
  const nativeFriends = player => `/v3/profiles/${player.id}/friends?spaceId=${ubi.SPACE_ID}`;
  assert.equal((await f.request(nativeFriends(a))).status, 401);
  assert.equal((await c.native(nativeFriends(a))).status, 403);
  assert.deepEqual((await c.native(nativeFriends(c))).data, { friends: [] });
  const [outgoing] = (await a.native(nativeFriends(a))).data.friends;
  assert.deepEqual(outgoing, { pid: b.id, state: "PendingSentInvite", lastModified: outgoing.lastModified });
  assert.match(outgoing.lastModified, /\.\d{7}Z$/u);
  assert.deepEqual((await b.native(nativeFriends(b))).data.friends, [
    { pid: a.id, state: "PendingReceivedInvite", lastModified: outgoing.lastModified },
  ]);
  assert.equal((await b.action("friends", "send", a.id)).status, 409);
  assert.equal((await a.action("friends", "accept", b.id)).status, 404);
  assert.equal((await c.action("friends", "accept", a.id)).status, 404);
  assert.deepEqual((await c.snapshot()).data.requests, []);
  assert.equal((await a.snapshot({ "if-none-match": empty.etag })).status, 200);
  assert.deepEqual((await b.snapshot()).data.requests, [{ id: a.id, username: a.name, direction: "incoming" }]);
  f.advance(1000);
  assert.equal((await b.action("friends", "accept", a.id)).status, 204);
  assert.deepEqual(await presence(a), [status(a, "online"), status(b, "online")]);
  assert.deepEqual(await presence(c), [status(c, "online")]);
  const [friend] = (await a.native(nativeFriends(a))).data.friends;
  assert.deepEqual(friend, { pid: b.id, state: "Friends", lastModified: ubi.ubiTime(Date.parse(outgoing.lastModified) + 1000) });
  f.advance(1000);
  assert.equal((await b.action("friends", "accept", a.id)).status, 204);
  assert.deepEqual((await a.native(nativeFriends(a))).data.friends, [friend]);
  assert.deepEqual((await a.snapshot()).data.friends, [{ id: b.id, userId: connectUserId(b.id), username: b.name, online: true, sameBuild: true }]);
  assert.notEqual(connectUserId(b.id), b.id);
  const reopened = openAccountStore(f.directory);
  try { assert.equal(reopened.relationships(b.id)[0].accepted, 1); }
  finally { reopened.close(); }
  b.start();
  assert.deepEqual(f.transitions, [a, b, c].map(({ id }) => ({ id, online: true })));
  f.advance(90_001);
  f.prune();
  f.prune();
  assert.deepEqual(f.transitions.slice(3), [a, b, c].map(({ id }) => ({ id, online: false })));
  assert.equal((await a.snapshot()).data.friends[0].online, false);
  assert.deepEqual(await presence(a), [status(a, "offline"), status(b, "offline")]);
  assert.equal((await a.action("friends", "remove", connectUserId(b.id))).status, 204);
  assert.deepEqual((await b.snapshot()).data.friends, []);
  assert.deepEqual((await b.native(nativeFriends(b))).data, { friends: [] });
  assert.equal((await a.action("friends", "send", b.id)).status, 204);
  assert.equal((await b.action("friends", "decline", a.id)).status, 204);
  assert.equal((await a.action("friends", "send", b.id)).status, 204);
  assert.equal((await a.action("friends", "cancel", b.id)).status, 204);
  assert.deepEqual((await b.snapshot()).data.requests, []);
  // Native POST /v2/profiles/{id}/friends sends a friend request from in-game Player Options.
  const invited = await a.native(nativeFriends(a), { body: { friends: [b.id], spaceId: ubi.SPACE_ID } });
  assert.equal(invited.status, 200);
  assert.deepEqual(invited.data, { failures: [] });
  assert.deepEqual((await b.snapshot()).data.requests, [{ id: a.id, username: a.name, direction: "incoming" }]);
  assert.equal((await a.native(nativeFriends(b), { body: { friends: [a.id] } })).status, 403);
  assert.equal((await b.action("friends", "decline", a.id)).status, 204);
});

test("party invite acceptance moves a solo roster and keeps a private canonical party", async t => {
  const f = await setup(t);
  const a = await f.player("Alpha"), b = await f.player("Beta"), c = await f.player("Gamma", SEASON_2);
  const created = (await a.createParty()).data, solo = (await b.createParty()).data;
  const preferences = await a.native(`/v1/profiles/${a.id}/preferences/standard`);
  assert.equal(preferences.status, 200);
  assert.equal(created.crossPlayEnabled, preferences.data.crossPlayEnabled);
  assert.notEqual(created.partyId, solo.partyId);
  assert.equal((await b.createParty()).data.partyId, solo.partyId);
  for (const friend of [b, c]) {
    assert.equal((await a.action("friends", "send", friend.id)).status, 204);
    assert.equal((await friend.action("friends", "accept", a.id)).status, 204);
  }
  assert.equal((await a.action("party", "invite", c.id)).status, 409);
  assert.equal((await a.action("party", "invite", b.id)).status, 204);
  const [invite] = (await b.snapshot()).data.invites;
  assert.equal(invite.direction, "incoming");
  const nativeInvites = player => `/v1/profiles/${player.id}/parties/invitations?spaceId=${ubi.SPACE_ID}`;
  assert.equal((await f.request(nativeInvites(b))).status, 401);
  assert.equal((await c.native(nativeInvites(b))).status, 403);
  assert.deepEqual((await c.native(nativeInvites(c))).data, { invitations: [] });
  assert.deepEqual((await a.native(nativeInvites(a))).data, { invitations: [] });
  assert.deepEqual((await b.native(nativeInvites(b) + "&offset=1&limit=1")).data, { invitations: [] });
  const [nativeInvite] = (await b.native(nativeInvites(b))).data.invitations;
  assert.deepEqual(nativeInvite, { partyId: created.partyId, inviterProfileId: a.id, inviteeProfileId: b.id,
    obj: {}, createdAt: nativeInvite.createdAt, lastModifiedAt: nativeInvite.createdAt,
    expiresAt: nativeInvite.expiresAt, crossPlayEnabled: created.crossPlayEnabled, isFirstPartyInvitation: false });
  assert.equal(Date.parse(nativeInvite.expiresAt) - Date.parse(nativeInvite.createdAt), 120_000);
  assert.deepEqual((await c.snapshot()).data.invites, []);
  assert.equal((await c.action("party", "accept", invite.id)).status, 404);
  assert.equal((await b.action("party", "accept", invite.id)).status, 204);
  assert.deepEqual((await b.native(nativeInvites(b))).data, { invitations: [] });
  assert.equal((await b.action("party", "accept", invite.id)).status, 204);
  const party = (await b.snapshot()).data.party;
  assert.equal(party.ownerProfileId, a.id);
  assert.deepEqual(party.members.map(p => p.id), [a.id, b.id]);
  assert.deepEqual((await a.snapshot()).data.party, party);
  assert.equal((await b.createParty()).data.partyId, party.partyId);
  assert.equal((await b.native(`/v1/parties/${solo.partyId}`)).status, 404);
  assert.deepEqual((await b.native(`/v1/parties/${party.partyId}/members`)).data.members.map(p => p.profileId), [a.id, b.id]);
  assert.equal(f.authority.party(solo.partyId, SEASON_3), null);
  assert.equal(f.authority.party(party.partyId, SEASON_2), null);
  assert.deepEqual(f.authority.party(party.groupId, SEASON_3).members, [a.id, b.id]);
  assert.equal(f.authority.playerParty(b.id, SEASON_3).id, party.partyId);
  assert.equal((await b.action("party", "kick", a.id)).status, 403);
  for (const player of [a, b]) {
    const cleanup = await player.native(`/v1/spaces/${ubi.SPACE_ID}/parties/${party.partyId}/members/${player.id}`,
      { method: "DELETE" });
    assert.equal(cleanup.status, 200);
    assert.equal((await player.createParty()).data.partyId, party.partyId);
  }
  assert.deepEqual((await b.snapshot()).data.party, party, "native world transition preserves the shared roster");
  f.advance(85_000);
  b.start();
  f.advance(5_001);
  const remaining = (await b.snapshot()).data.party;
  assert.equal(remaining.ownerProfileId, b.id);
  assert.equal(Number(remaining.revision), Number(party.revision) + 1);
  assert.deepEqual(remaining.members.map(p => p.id), [b.id]);
});

test("simultaneous party accepts cannot take the same last seat", async t => {
  const f = await setup(t);
  const leader = await f.player("Leader");
  await leader.createParty();
  const pending = [];
  for (let i = 0; i < 6; i++) {
    const player = await f.player(`Player${i}`);
    await leader.action("friends", "send", player.id);
    await player.action("friends", "accept", leader.id);
    await leader.action("party", "invite", player.id);
    const [invite] = (await player.snapshot()).data.invites;
    if (i < 4) assert.equal((await player.action("party", "accept", invite.id)).status, 204);
    else pending.push([player, invite.id]);
  }
  const outcomes = await Promise.all(pending.map(([player, id]) => player.action("party", "accept", id)));
  assert.deepEqual(outcomes.map(result => result.status).sort(), [204, 409]);
  assert.equal((await leader.snapshot()).data.party.members.length, 6);
  const [other, id] = pending[outcomes.findIndex(result => result.status === 409)];
  f.advance(120_000);
  assert.equal((await other.action("party", "accept", id)).status, 404);
});
