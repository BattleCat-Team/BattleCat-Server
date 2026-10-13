import assert from "node:assert/strict";
import { test } from "node:test";
import { createPartyService } from "../src/parties.js";

const owner = "c0d3c0d3-c0d3-c0d3-c0d3-c0d3c0d3c0d3";
const other = "c0d3c0d3-c0d3-c0d3-c0d3-000000000002";
const space = "30101a43-422c-4c6b-ab19-e6ea319a5dfa";
const url = p => new URL(p, "https://local.invalid");
const body = o => Buffer.from(JSON.stringify(o));

test("party lifecycle keeps its owner, client object, members and grant consistent", () => {
  const service = createPartyService();
  const created = service("POST", url(`/v1/spaces/${space}/parties`), owner,
    body({ ownerProfileId: owner, obj: { mode: "local" }, options: { crossPlayEnabled: true } }));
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
  const member = service("GET", url(`${prefix}/members`), owner).body.members[0];
  assert.equal(member.profileId, owner);
  assert.equal(typeof member.revision, "string");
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
  assert.equal(service("POST", path, owner, body({})).status, 503);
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
