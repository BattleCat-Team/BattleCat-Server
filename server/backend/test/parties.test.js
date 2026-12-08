import assert from "node:assert/strict";
import { mock, test } from "node:test";
import { createPartyService } from "../src/parties.js";

const owner = "c0d3c0d3-c0d3-c0d3-c0d3-c0d3c0d3c0d3";
const other = "c0d3c0d3-c0d3-c0d3-c0d3-000000000002";
const space = "30101a43-422c-4c6b-ab19-e6ea319a5dfa";
const url = p => new URL(p, "https://local.invalid");
const body = o => Buffer.from(JSON.stringify(o));

test("party lifecycle keeps its owner, client object, members and grant consistent", () => {
  const service = createPartyService();
  const created = service("POST", url(`/v1/spaces/${space}/parties`), owner,
    body({ ownerProfileId: owner, obj: { mode: "local" }, options: {} }));
  assert.equal(created.status, 200);
  const party = created.body;
  assert.deepEqual(party.obj, { mode: "local" });
  assert.equal(party.ownerProfileId, owner);
  assert.equal(party.lockState, "Unlocked");
  assert.equal(typeof party.revision, "string", "native revision parser rejects JSON numbers");
  assert.equal(party.crossPlayEnabled, true);
  const prefix = `/v1/parties/${party.partyId}`;
  assert.deepEqual(service("GET", url(`/v1/profiles/${owner}/parties?spaceId=${space}`), owner).body.parties, [party]);
  assert.deepEqual(service("GET", url(`/v1/profiles/${other}/parties?spaceId=${space}`), other).body.parties, []);
  const roster = service("GET", url(`${prefix}/members`), owner).body;
  assert.equal(roster.ownerProfileId, owner);
  const [member] = roster.members;
  assert.equal(member.profileId, owner);
  assert.equal(typeof member.revision, "number", "native member parser rejects a string revision");
  assert.equal(member.obj.platformId, `Uplay:${owner}`);
  const grant = service("POST", url(`${prefix}/accessTokens`), owner, body({}));
  assert.equal(grant.status, 200);
  assert.equal(grant.body.accessToken.length, 43);
  assert.equal(grant.body.expiresAt, party.expiresAt);
  assert.deepEqual(service("POST", url(`${prefix}/accessTokens`), owner, body({})), grant);
  assert.equal(service("POST", url(`${prefix}/accessTokens`), other, body({})).status, 403);
  const registration = { spaceId: space, applicationIds: ["66333333-e688-4d1f-b693-39267e890df2"] };
  const registrationPath = url(`/v1/profiles/${owner}/parties/${party.partyId}/autoRemoveOnDisconnect`);
  assert.deepEqual(service("PUT", registrationPath, owner, body(registration)), { status: 200, body: registration });
  assert.equal(service("PUT", registrationPath, owner, body({})).status, 400);
  assert.equal(service("PUT", registrationPath, other, body(registration)).status, 403);
  assert.equal(service("PUT", url(`/v1/profiles/${other}/parties/${party.partyId}/autoRemoveOnDisconnect`), owner, body(registration)).status, 403);
  assert.equal(service("DELETE", url(prefix), owner).status, 204);
  assert.equal(service("GET", url(prefix), owner).status, 404);
  assert.equal(service("PUT", registrationPath, owner, body(registration)).status, 404);
});

test("party storage is bounded and expired records release capacity", () => {
  let time = 1000;
  const service = createPartyService({ now: () => time, maxParties: 1 });
  const path = url(`/v1/spaces/${space}/parties`);
  const first = service("POST", path, owner, body({}));
  assert.equal(first.status, 200);
  assert.equal(service("POST", path, other, body({})).status, 503);
  time += 3_600_001;
  assert.equal(service("GET", url(`/v1/parties/${first.body.partyId}`), owner).status, 404);
  assert.equal(service("POST", path, owner, body({})).status, 200);
});

test("configured local party is stable and idempotent across startup jobs", () => {
  const id = "11111111-1111-1111-1111-111111111111";
  const service = createPartyService({ localPartyId: id });
  const path = url(`/v1/spaces/${space}/parties`);
  const first = service("POST", path, owner, body({ ownerProfileId: owner }));
  const second = service("POST", path, owner, body({ ownerProfileId: owner }));
  assert.equal(first.body.partyId, id);
  assert.deepEqual(second, first);
  assert.deepEqual(service("GET", url(`/v1/profiles/${owner}/parties?spaceId=${space}`), owner).body.parties, [first.body]);
  const anotherOwner = service("POST", path, other, body({ ownerProfileId: other }));
  assert.equal(anotherOwner.status, 200);
  assert.notEqual(anotherOwner.body.partyId, id);
  assert.equal(anotherOwner.body.ownerProfileId, other);
});

test("invalid party bodies and mismatched owners do not create records", () => {
  const service = createPartyService();
  const path = url(`/v1/spaces/${space}/parties`);
  for (const payload of [Buffer.from("{"), body([]), body({ obj: "{}" }), body({ ownerProfileId: other })])
    assert.equal(service("POST", path, owner, payload).status, 400);
  assert.deepEqual(service("GET", url(`/v1/profiles/${owner}/parties`), owner).body.parties, []);
});

test("party actions push complete notifications to the affected players", () => {
  const pushed = [];
  const auth = { isPlaying: () => true, findAccount: () => null, publishPartyRoster: () => {},
    removePartyRoster: () => {}, relationships: id => [{ id: id === owner ? other : owner, accepted: true }] };
  const service = createPartyService({ auth, notify: (to, type, content) => pushed.push([to, type, content]) });
  const take = type => pushed.splice(0).filter(message => message[1] === type).map(([to, , content]) => ({ to, content }));
  service.action(owner, space, "build", "create");
  service.action(owner, space, "build", "invite", other);
  const [sent] = take("PARTY_INVITATION_SENT");
  assert.equal(sent.to, other);
  assert.equal(sent.content.inviterProfileId, owner);
  assert.equal(sent.content.crossPlayEnabled, true);
  service.action(other, space, "build", "accept", service.snapshot(other, space, "build").invites[0].id);
  const accepted = take("PARTY_INVITATION_ACCEPTED");
  assert.deepEqual(accepted.map(message => message.to), [owner, other]);
  assert.equal(accepted[0].content.inviteeProfileId, other);
  assert.ok(accepted[1].content.acceptedAt);
  const read = () => service("GET", url(`/v1/profiles/${owner}/parties?spaceId=${space}`), owner, undefined, "build").body.parties[0];
  const before = read();
  const path = url(`/v1/spaces/${space}/parties/${before.partyId}`);
  const update = { ownerProfileId: owner, obj: { wantsMatchmaking: true }, revision: before.revision };
  assert.equal(service("PUT", path, other, body(update), "build").status, 403);
  assert.deepEqual(service("PUT", path, owner, body(update), "build").body.obj, update.obj);
  assert.equal(service("PUT", path, owner, body(update), "build").status, 409);
  assert.deepEqual(take("PARTY_PARTY_UPDATED").map(message => message.content.obj), [update.obj, update.obj]);
  const emptyId = "00000000-0000-0000-0000-000000000000";
  const incomplete = { wantsMatchmaking: false, invitedSessionId: space, invitedPlaylist: emptyId, invitedPartyTeam: 0 };
  const cleared = { ...incomplete, invitedSessionId: emptyId, invitedPartyTeam: 0xffffffff };
  assert.deepEqual(service("PUT", path, owner, body({ obj: incomplete, revision: read().revision }), "build").body.obj, cleared);
  assert.deepEqual(take("PARTY_PARTY_UPDATED").map(message => message.content.obj), [cleared, cleared]);
  const complete = { ...incomplete, invitedPlaylist: other };
  assert.deepEqual(service("PUT", path, owner, body({ obj: complete, revision: read().revision }), "build").body.obj, complete);
  take();
  const currentRevision = read().revision;
  const member = url(`/v1/spaces/${space}/parties/${before.partyId}/members/${other}`);
  assert.equal(service("PUT", member, owner, body({ obj: {} }), "build").status, 403);
  assert.equal(service("PUT", member, other, body({ obj: { team: 1 } }), "build").status, 200);
  assert.deepEqual(take("PARTY_MEMBER_UPDATED").map(message => message.content.obj.team), [1, 1]);
  service.action(owner, space, "build", "promote", other);
  const [promoted] = take("PARTY_PARTY_OWNER_UPDATED");
  assert.equal(promoted.content.newOwnerProfileId, other);
  assert.equal(promoted.content.previousOwnerProfileId, owner);
  assert.equal(promoted.content.promotionOrigin, "Manual");
  const cached = { ownerProfileId: other, obj: { wantsMatchmaking: false }, revision: currentRevision };
  assert.equal(service("PUT", path, owner, body(cached), "build").status, 403);
  assert.deepEqual(service("PUT", path, other, body(cached), "build").body.obj, cached.obj);
  service.action(other, space, "build", "kick", owner);
  const [removed] = take("PARTY_MEMBER_REMOVED");
  assert.equal(removed.content.removerProfileId, other);
  assert.equal(removed.content.removedProfileId, owner);
  assert.ok(removed.content.removedAt);
  // The kicked client is told it joined its next party.
  mock.timers.enable({ apis: ["setTimeout"] });
  const next = service("POST", url(`/v1/spaces/${space}/parties`), owner, body({}), "build").body;
  mock.timers.tick(1000);
  mock.timers.reset();
  const [added] = take("PARTY_MEMBER_ADDED");
  assert.equal(added.to, owner);
  assert.equal(added.content.partyId, next.partyId);
});

test("only the leader locks a party and members are told", () => {
  const pushed = [];
  const service = createPartyService({ notify: (to, type, fields) => pushed.push([to, type, fields.lockState]) });
  const { partyId } = service("POST", url(`/v1/spaces/${space}/parties`), owner, body({})).body;
  const path = url(`/v1/spaces/${space}/parties/${partyId}/lockstate`);
  assert.equal(service("PUT", path, other, body({ lockState: "locking" })).status, 403);
  assert.equal(service("PUT", path, owner, body({ lockState: "locking" })).status, 200);
  assert.equal(service("GET", url(`/v1/parties/${partyId}`), owner).body.lockState, "Locked");
  assert.deepEqual(pushed, [[owner, "PARTY_PARTY_LOCKSTATE_UPDATED", "Locked"]]);
  service("PUT", path, owner, body({ lockState: "unlocking" }));
  assert.equal(service("GET", url(`/v1/parties/${partyId}`), owner).body.lockState, "Unlocked");
});

test("a self delete leaves a shared party only when no create follows", () => {
  let time = 1_000_000;
  const auth = { isPlaying: () => true, findAccount: () => null, publishPartyRoster: () => {},
    removePartyRoster: () => {}, relationships: id => [{ id: id === owner ? other : owner, accepted: true }] };
  const service = createPartyService({ auth, now: () => time });
  service.action(owner, space, "build", "create");
  service.action(owner, space, "build", "invite", other);
  service.action(other, space, "build", "accept", service.snapshot(other, space, "build").invites[0].id);
  const { partyId } = service.snapshot(other, space, "build").party;
  const member = url(`/v1/spaces/${space}/parties/${partyId}/members/${other}`);
  const size = () => service.snapshot(owner, space, "build").party.members.length;
  // World transition.
  service("DELETE", member, other, undefined, "build");
  service("POST", url(`/v1/spaces/${space}/parties`), other, body({}), "build");
  time += 60_000;
  assert.equal(size(), 2);
  // Leave Party.
  service("DELETE", member, other, undefined, "build");
  time += 5_999;
  assert.equal(size(), 2);
  time += 1;
  assert.equal(size(), 1);
  assert.equal(service.snapshot(other, space, "build").party, null);
  // The remaining member's client reacts with a delete of its own.
  service("DELETE", url(`/v1/spaces/${space}/parties/${partyId}/members/${owner}`), owner, undefined, "build");
  time += 60_000;
  assert.equal(size(), 1);
});

test("the successor can queue after the leader leaves and rejoins", () => {
  let time = 1_000_000;
  const build = "build";
  const auth = { isPlaying: () => true, publishPartyRoster: () => {}, removePartyRoster: () => {},
    relationships: id => [{ id: id === owner ? other : owner, accepted: true }] };
  const service = createPartyService({ auth, now: () => time });
  const snapshot = profile => service.snapshot(profile, space, build);
  const action = (profile, operation, id) => service.action(profile, space, build, operation, id);
  const join = (leader, guest) => {
    assert.equal(action(leader, "invite", guest).status, 204);
    assert.equal(action(guest, "accept", snapshot(guest).invites[0].id).status, 204);
  };
  action(owner, "create");
  join(owner, other);
  const { partyId, revision: cachedRevision } = snapshot(other).party;
  const path = `/v1/spaces/${space}/parties/${partyId}`;
  const queue = (profile, revision) => service("PUT", url(path), profile,
    body({ ownerProfileId: profile, revision, obj: { wantsMatchmaking: true } }), build);

  assert.equal(queue(owner, cachedRevision).status, 200);
  assert.equal(service("DELETE", url(`${path}/members/${owner}`), owner, undefined, build).status, 200);
  time += 6_000;
  assert.equal(snapshot(other).party.ownerProfileId, other);
  join(other, owner);
  assert.deepEqual(snapshot(other).party.members, [other, owner]);
  assert.equal(queue(owner, cachedRevision).status, 403);
  const queued = queue(other, cachedRevision);
  assert.equal(queued.status, 200);
  assert.equal(queued.body.obj.wantsMatchmaking, true);
  assert.equal(queue(other, cachedRevision).status, 409);
  assert.equal(queue(other, String(Number(queued.body.revision) + 1)).status, 409);
});
