import { randomBytes, randomUUID } from "node:crypto";
import ubi from "./ubi.cjs";

export const UUID = /^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/iu;
const PARTY_TTL = 3_600_000;
const INVITE_TTL = 120_000;
const MAX_MEMBERS = 6;
// World transitions delete and re-create a membership within a few seconds; Leave Party does not re-create it.
const LEAVE_GRACE = 6_000;
const EMPTY_UUID = "00000000-0000-0000-0000-000000000000";
const error = (status, code) => ({ status, body: { error: code } });

function partyPage(rows, query) {
  const offset = Math.max(0, Number.parseInt(query.get("offset") ?? "0", 10) || 0);
  const limit = Math.min(64, Math.max(0, Number.parseInt(query.get("limit") ?? "20", 10) || 0));
  return rows.slice(offset, offset + limit);
}

// The native schema requires all eleven fields, an object-valued obj and exact lock casing.
export function createPartyService({
  now = Date.now,
  maxParties = 4096,
  localPartyId = process.env.XD_LOCAL_PARTY_ID,
  auth,
  notify = () => {},
} = {}) {
  if (localPartyId !== undefined && !UUID.test(localPartyId))
    throw new Error("XD_LOCAL_PARTY_ID must be a UUID");
  const parties = new Map();
  const invites = new Map();
  const memberView = (id, member) => {
    const name = auth?.findAccount(id)?.username ?? id;
    return { profileId: id, obj: { name, pseudonym: name, ...member.obj, platformId: `Uplay:${id}` },
      addedAt: new Date(member.joinedAt).toISOString(), lastModifiedAt: new Date(member.modifiedAt).toISOString(),
      revision: member.revision };
  };
  const newMember = time => ({ joinedAt: time, modifiedAt: time, obj: {}, revision: 1 });
  const find = (profileId, space, build) => [...parties.values()].find(record =>
    record.party.spaceId === space && record.build === build && record.members.has(profileId));

  function save(record, previous) {
    const { party, build, deadline, members } = record;
    if (build) auth?.publishPartyRoster(party.partyId, party.groupId, build, deadline, {
      id: party.partyId, groupId: party.groupId, leader: party.ownerProfileId, revision: String(record.rosterRevision),
      members: [...members.keys()],
    }, previous?.party.partyId);
    parties.set(party.partyId, record);
    if (previous) forget(previous);
  }

  function destroy(record) {
    if (record.build) auth?.removePartyRoster(record.party.partyId);
    forget(record);
  }

  const kicked = new Set();

  function forget(record) {
    parties.delete(record.party.partyId);
    for (const [id, invite] of invites) if (invite.partyId === record.party.partyId) withdraw(id, invite);
  }

  // The client rejects a notification that lacks any of its type's fields.
  function inviteNotice(to, type, invite, fields) {
    notify(to, `PARTY_INVITATION_${type}`, { partyId: invite.partyId, groupId: invite.groupId,
      inviteeProfileId: invite.to, isFirstPartyInvitation: false, crossPlayEnabled: invite.crossPlayEnabled, ...fields });
  }

  function withdraw(id, invite) {
    invites.delete(id);
    if (invite.state === "pending") inviteNotice(invite.to, "CANCELLED", invite, { cancelledAt: new Date(now()).toISOString() });
  }

  // Native clients refresh their roster from these; every old and new member needs to hear.
  function announce(record, members, leader, time, remover, origin) {
    const { partyId, groupId, ownerProfileId } = record.party;
    const at = new Date(time).toISOString();
    const everyone = new Set([...record.members.keys(), ...members.keys()]);
    for (const [profileId, member] of members) if (!record.members.has(profileId))
      for (const to of everyone) notify(to, "PARTY_MEMBER_ADDED",
        { partyId, groupId, profileId, addedAt: new Date(member.joinedAt).toISOString() });
    for (const profileId of record.members.keys()) if (!members.has(profileId))
      for (const to of everyone) notify(to, "PARTY_MEMBER_REMOVED", { partyId, groupId,
        removerProfileId: remover ?? profileId, removedProfileId: profileId, removedAt: at });
    if (leader !== ownerProfileId) for (const to of members.keys()) notify(to, "PARTY_PARTY_OWNER_UPDATED", {
      partyId, groupId, newOwnerProfileId: leader, previousOwnerProfileId: ownerProfileId,
      newOwnerPlatform: "Uplay", promotionOrigin: origin, lastModifiedAt: at });
  }

  function revise(record, members, leader, time, { previous, remover, origin = "Manual", data } = {}) {
    const tokens = new Map([...record.tokens].filter(([id]) => members.has(id)));
    const registrations = new Map([...record.registrations].filter(([id]) => members.has(id)));
    const obj = { ...(data ?? record.party.obj) };
    // A session without a playlist starts a native rejoin that the matchmaker cannot complete.
    // The proxy delivers party assignments directly to each member through the group service.
    if (typeof obj.invitedSessionId === "string" && obj.invitedSessionId !== EMPTY_UUID &&
        (obj.invitedPlaylist ?? EMPTY_UUID) === EMPTY_UUID) {
      obj.invitedSessionId = EMPTY_UUID;
      obj.invitedPartyTeam = 0xffffffff;
    }
    const membershipChanged = members.size !== record.members.size;
    // Matchmaking reservations follow the roster; the leader's party data changes must not cancel them.
    const rosterRevision = record.rosterRevision +
      (leader === record.party.ownerProfileId && !membershipChanged ? 0 : 1);
    // Roster notifications refresh members without returning the party revision.
    const revision = data !== undefined || membershipChanged
      ? String(Number(record.party.revision) + 1) : record.party.revision;
    // A successor may still hold a revision from before the previous owner's writes.
    // Once the current owner writes, reject revisions older than that write.
    const minOwnerRevision = leader !== record.party.ownerProfileId ? 1
      : data !== undefined ? Number(revision) : record.minOwnerRevision;
    if (Object.hasOwn(obj, "ownerPlatformId")) obj.ownerPlatformId = `Uplay:${leader}`;
    save({ ...record, rosterRevision, minOwnerRevision, members, tokens, registrations, party: { ...record.party, obj, ownerProfileId: leader,
      lastModifiedAt: new Date(time).toISOString(), revision } }, previous);
    for (const [id, invite] of invites) if (invite.partyId === record.party.partyId &&
      invite.state === "pending" && invite.from !== leader) withdraw(id, invite);
    announce(record, members, leader, time, remover, origin);
  }

  function leave(record, profileId, time, remover = profileId) {
    if (remover !== profileId) kicked.add(profileId);
    const members = new Map(record.members);
    members.delete(profileId);
    if (!members.size) destroy(record);
    else revise(record, members, profileId === record.party.ownerProfileId ? members.keys().next().value : record.party.ownerProfileId,
      time, { remover, origin: "Leave" });
    for (const [id, invite] of invites) if (invite.partyId === record.party.partyId && invite.from === profileId) withdraw(id, invite);
  }

  function prune(time) {
    for (const record of parties.values()) {
      if (auth && record.build && record.managed) {
        const members = new Map(record.members);
        for (const [id, member] of members) if (member.joinedAt + 90_000 <= time && !auth.isPlaying(id, record.build))
          members.delete(id);
        if (!members.size) { destroy(record); continue; }
        if (members.size !== record.members.size) {
          const leader = members.has(record.party.ownerProfileId) ? record.party.ownerProfileId : members.keys().next().value;
          revise(record, members, leader, time, { origin: "Disconnect" });
        }
        // The last member's client deletes its membership too and keeps showing itself as the leader.
        for (const [id, member] of members) if (member.leftAt + LEAVE_GRACE <= time) {
          const shared = parties.get(record.party.partyId);
          delete member.leftAt;
          if (shared.members.size > 1) leave(shared, id, time);
        }
      }
      const current = parties.get(record.party.partyId);
      if (current.deadline - time < INVITE_TTL) {
        if (auth && current.build && [...current.members.keys()].some(id => auth.isPlaying(id, current.build))) {
          const deadline = time + PARTY_TTL;
          save({ ...current, deadline, party: { ...current.party, expiresAt: new Date(deadline).toISOString() } });
        } else if (current.deadline <= time) destroy(current);
      }
    }
    for (const [id, invite] of invites) if (invite.expiresAt <= time) {
      invites.delete(id);
      if (invite.state === "pending") for (const to of [invite.from, invite.to]) inviteNotice(to, "EXPIRED", invite, {
        inviterProfileId: invite.from, expiresAt: new Date(invite.expiresAt).toISOString(), expiredAt: new Date(time).toISOString() });
    }
  }

  function partyService(method, url, profileId, rawBody, build) {
    const path = url.pathname;
    const create = /\/spaces\/([^/]+)\/parties$/u.exec(path);
    const list = /\/profiles\/([^/]+)\/parties$/u.exec(path);
    const received = /\/profiles\/([^/]+)\/parties\/invitations$/u.exec(path);
    const byId = /\/parties\/([^/]+)(?:\/(accessTokens|members|lockstate))?$/u.exec(path);
    const autoRemove = /\/profiles\/([^/]+)\/parties\/([^/]+)\/autoRemoveOnDisconnect$/u.exec(path);
    const membership = /\/spaces\/([^/]+)\/parties\/([^/]+)\/members\/([^/]+)$/u.exec(path);
    if (!create && !list && !received && !byId && !autoRemove && !membership) return null;
    if (!profileId) return { status: 401, body: { error: "invalid_session" } };
    const time = now();
    prune(time);
    let input = {};
    if (method === "POST" || method === "PUT") {
      try { input = rawBody?.length ? JSON.parse(rawBody.toString("utf8")) : {}; }
      catch { return { status: 400, body: { error: "invalid_json" } }; }
      if (!input || typeof input !== "object" || Array.isArray(input))
        return { status: 400, body: { error: "object_required" } };
    }
    if (create && method === "POST") {
      const owner = input.ownerProfileId ?? profileId;
      if (!UUID.test(create[1]) || !UUID.test(owner) || owner !== profileId)
        return { status: 400, body: { error: "invalid_party_identity" } };
      if (input.obj !== undefined && (!input.obj || typeof input.obj !== "object" || Array.isArray(input.obj)))
        return { status: 400, body: { error: "party_obj_required" } };
      // Two startup jobs create the party; keep its ID stable for group-token routing.
      const existing = find(owner, create[1], build);
      if (existing) {
        delete existing.members.get(owner).leftAt;
        return { status: 200, body: existing.party };
      }
      if (parties.size >= maxParties) return { status: 503, body: { error: "party_capacity" } };
      const deadline = time + PARTY_TTL;
      const obj = input.obj ?? {};
      if (Object.hasOwn(obj, "ownerPlatformId")) obj.ownerPlatformId = `Uplay:${owner}`;
      const party = {
        partyId: (localPartyId && !parties.has(localPartyId) && localPartyId) || randomUUID(),
        ownerProfileId: owner, spaceId: create[1],
        groupId: randomUUID(), obj,
        createdAt: new Date(time).toISOString(), lastModifiedAt: new Date(time).toISOString(),
        // The native parser expects a string, not a JSON number.
        lockState: "Unlocked", expiresAt: new Date(deadline).toISOString(), revision: "1",
        crossPlayEnabled: ubi.CROSSPLAY_ENABLED,
      };
      save({ party, deadline, build, members: new Map([[owner, newMember(time)]]),
        tokens: new Map(), registrations: new Map(), managed: false, rosterRevision: 1, minOwnerRevision: 1 });
      // A kicked client creates its next party but keeps showing the old roster until told it joined.
      if (kicked.delete(owner)) setTimeout(() => notify(owner, "PARTY_MEMBER_ADDED",
        { partyId: party.partyId, groupId: party.groupId, profileId: owner, addedAt: party.createdAt }), 1000);
      return { status: 200, body: party };
    }
    if (list && method === "GET") {
      const space = url.searchParams.get("spaceId");
      const rows = [...parties.values()]
        .filter(r => r.build === build && r.members.has(profileId) && r.members.has(list[1]) &&
          (!space || r.party.spaceId === space)).map(r => r.party);
      return { status: 200, body: { parties: partyPage(rows, url.searchParams) } };
    }
    if (received && method === "GET") {
      if (received[1] !== profileId) return error(403, "invitee_required");
      const space = url.searchParams.get("spaceId");
      const rows = [...invites.values()].filter(invite => invite.to === profileId && invite.build === build &&
        invite.state === "pending" && (!space || parties.get(invite.partyId).party.spaceId === space));
      return { status: 200, body: { invitations: partyPage(rows, url.searchParams).map(invite => {
        const createdAt = new Date(invite.createdAt).toISOString();
        return { partyId: invite.partyId, inviterProfileId: invite.from, inviteeProfileId: invite.to,
          obj: {}, createdAt, lastModifiedAt: createdAt, expiresAt: new Date(invite.expiresAt).toISOString(),
          crossPlayEnabled: invite.crossPlayEnabled, isFirstPartyInvitation: false };
      }) } };
    }
    // Each client publishes its own team, session and matchmaking token.
    if (membership && method === "PUT") {
      const [, space, id, target] = membership;
      const record = parties.get(id);
      const member = record?.build === build && record.party.spaceId === space && record.members.get(target);
      if (!member) return error(404, "party_member_not_found");
      if (target !== profileId) return error(403, "party_member_required");
      if (!input.obj || typeof input.obj !== "object" || Array.isArray(input.obj)) return error(400, "party_obj_required");
      Object.assign(member, { obj: input.obj, modifiedAt: time, revision: member.revision + 1 });
      const body = memberView(target, member);
      for (const to of record.members.keys()) notify(to, "PARTY_MEMBER_UPDATED", { partyId: id, groupId: record.party.groupId,
        profileId: target, obj: body.obj, lastModifiedAt: body.lastModifiedAt });
      return { status: 200, body };
    }
    if (membership && method === "DELETE") {
      const [, space, id, member] = membership;
      const record = parties.get(id);
      if (record && record.build === build && record.party.spaceId === space && record.members.has(member)) {
        if (profileId !== member && profileId !== record.party.ownerProfileId) return error(403, "party_owner_required");
        // The frontend also deletes its own membership during world transitions, so a
        // shared roster only drops it once no re-create has followed.
        if (!record.managed || profileId !== member) leave(record, member, time, profileId);
        else record.members.get(member).leftAt = time;
      } else if (profileId !== member) return error(403, "party_owner_required");
      return { status: 200, body: {} };
    }
    if (!byId && !autoRemove) return { status: 405, body: { error: "unsupported_party_method" } };
    const record = parties.get(autoRemove ? autoRemove[2] : byId[1]);
    if (!record || record.build !== build) return error(404, "party_not_found");
    if (!record.members.has(profileId)) return error(403, "party_member_required");
    if (autoRemove) {
      if (autoRemove[1] !== profileId) return { status: 403, body: { error: "party_owner_required" } };
      if (method !== "PUT") return { status: 405, body: { error: "unsupported_party_method" } };
      if (input.spaceId !== record.party.spaceId || !Array.isArray(input.applicationIds) ||
          input.applicationIds.length > 64 || input.applicationIds.some(id => typeof id !== "string" || !UUID.test(id)))
        return { status: 400, body: { error: "invalid_auto_remove_registration" } };
      const registration = { spaceId: input.spaceId, applicationIds: [...new Set(input.applicationIds)] };
      record.registrations.set(profileId, registration);
      return { status: 200, body: registration };
    }
    if (method === "GET" && !byId[2]) return { status: 200, body: record.party };
    // The leader locks the party before moving it into a match; clients learn the result by push.
    if (method === "PUT" && byId[2] === "lockstate") {
      if (record.party.ownerProfileId !== profileId) return error(403, "party_owner_required");
      const lockState = { locking: "Locked", unlocking: "Unlocked" }[input.lockState];
      if (!lockState) return error(400, "invalid_lock_state");
      save({ ...record, party: { ...record.party, lockState } });
      const { partyId, groupId, expiresAt } = record.party;
      for (const to of record.members.keys())
        notify(to, "PARTY_PARTY_LOCKSTATE_UPDATED", { partyId, groupId, expiresAt, lockState });
      return { status: 200, body: {} };
    }
    // The leader shares matchmaking state through obj and hands over leadership through ownerProfileId.
    if (method === "PUT" && !byId[2]) {
      if (record.party.ownerProfileId !== profileId) return error(403, "party_owner_required");
      const { revision } = input;
      if (typeof revision !== "string" || !/^[1-9]\d*$/u.test(revision) ||
          Number(revision) < record.minOwnerRevision || Number(revision) > Number(record.party.revision))
        return error(409, "party_revision_conflict");
      const leader = input.ownerProfileId ?? profileId;
      if (!record.members.has(leader)) return error(404, "party_member_not_found");
      if (input.obj !== undefined && (!input.obj || typeof input.obj !== "object" || Array.isArray(input.obj)))
        return error(400, "party_obj_required");
      revise(record, new Map(record.members), leader, time, { data: input.obj ?? record.party.obj });
      const { party, members } = parties.get(record.party.partyId);
      for (const to of members.keys()) notify(to, "PARTY_PARTY_UPDATED", { partyId: party.partyId, groupId: party.groupId,
        ownerProfileId: party.ownerProfileId, obj: party.obj, lastModifiedAt: party.lastModifiedAt,
        crossPlayEnabled: party.crossPlayEnabled });
      return { status: 200, body: party };
    }
    if (method === "DELETE" && !byId[2]) {
      leave(record, profileId, time);
      return { status: 204, body: null };
    }
    if (method === "GET" && byId[2] === "members") {
      // The SDK rejects the whole list without ownerProfileId or with a string member revision, and the
      // game lists a member only once obj carries its platformId.
      return { status: 200, body: { ownerProfileId: record.party.ownerProfileId, members: [...record.members].map(([id, member]) => memberView(id, member)) } };
    }
    if (method === "POST" && byId[2] === "accessTokens") {
      if (!record.tokens.has(profileId)) record.tokens.set(profileId, randomBytes(32).toString("base64url"));
      return { status: 200, body: {
        accessToken: record.tokens.get(profileId), createdAt: record.party.createdAt,
        expiresAt: record.party.expiresAt,
      } };
    }
    return { status: 405, body: { error: "unsupported_party_method" } };
  }

  partyService.snapshot = (profile, space, build) => {
    prune(now());
    const record = find(profile, space, build);
    const party = record?.party;
    return {
      party: party ? { partyId: party.partyId, groupId: party.groupId, ownerProfileId: party.ownerProfileId,
        revision: party.revision, lockState: party.lockState, members: [...record.members.keys()] } : null,
      invites: [...invites.values()].filter(invite => invite.build === build &&
        invite.state === "pending" && (invite.to === profile || invite.from === profile)),
    };
  };

  partyService.action = (profile, space, build, action, id) => {
    const time = now();
    prune(time);
    const current = find(profile, space, build);
    if (action === "accept" || action === "decline" || action === "cancel") {
      const invite = invites.get(id);
      if (!invite || invite.build !== build || (action === "cancel" ? invite.from : invite.to) !== profile)
        return error(404, "invite_not_found");
      if (invite.state === action) return { status: 204, body: null };
      if (invite.state !== "pending") return error(409, "invite_resolved");
      if (action === "accept") {
        const target = parties.get(invite.partyId);
        if (!target || target.party.ownerProfileId !== invite.from || target.party.lockState !== "Unlocked")
          return error(409, "party_unavailable");
        if (!auth.relationships(profile).some(row => row.id === invite.from && row.accepted))
          return error(409, "friendship_ended");
        if (!auth.isPlaying(profile, build) || !auth.isPlaying(invite.from, build)) return error(409, "player_offline");
        if (current !== target) {
          if (current?.members.size > 1) return error(409, "leave_current_party");
          if (target.members.size >= MAX_MEMBERS) return error(409, "party_full");
          revise({ ...target, managed: true }, new Map([...target.members, [profile, newMember(time)]]), invite.from, time, { previous: current });
        }
      }
      invite.state = action;
      const at = new Date(time).toISOString();
      if (action === "cancel") inviteNotice(invite.to, "CANCELLED", invite, { cancelledAt: at });
      else {
        const [type, fields] = action === "accept" ? ["ACCEPTED", { acceptedAt: at }] : ["DECLINED", { declinedAt: at }];
        for (const to of [invite.from, invite.to]) inviteNotice(to, type, invite, fields);
      }
      return { status: 204, body: null };
    }
    if (action === "create") {
      if (!auth.isPlaying(profile, build)) return error(409, "player_offline");
      const created = partyService("POST", new URL(`https://local.invalid/v1/spaces/${space}/parties`), profile, undefined, build);
      return created.status === 200 ? { status: 204, body: null } : created;
    }
    if (!current) return action === "leave" ? { status: 204, body: null } : error(404, "party_not_found");
    if (action === "leave") {
      leave(current, profile, time);
      return { status: 204, body: null };
    }
    if (current.party.ownerProfileId !== profile) return error(403, "party_owner_required");
    if (action === "invite") {
      if (!auth.relationships(profile).some(row => row.id === id && row.accepted)) return error(404, "friend_not_found");
      if (!auth.isPlaying(profile, build) || !auth.isPlaying(id, build)) return error(409, "player_offline");
      if (current.members.has(id) || current.members.size >= MAX_MEMBERS || current.party.lockState !== "Unlocked")
        return error(409, "party_unavailable");
      const outstanding = [...invites.values()].filter(invite => invite.partyId === current.party.partyId);
      if (outstanding.some(invite => invite.to === id && invite.state === "pending")) return { status: 204, body: null };
      if (outstanding.length >= 32) return error(429, "invite_limit");
      const inviteId = randomUUID();
      const invite = { id: inviteId, partyId: current.party.partyId, groupId: current.party.groupId, build,
        crossPlayEnabled: current.party.crossPlayEnabled, from: profile, to: id,
        createdAt: time, expiresAt: time + INVITE_TTL, state: "pending" };
      invites.set(inviteId, invite);
      inviteNotice(id, "SENT", invite, { inviterProfileId: profile,
        createdAt: new Date(time).toISOString(), expiresAt: new Date(invite.expiresAt).toISOString() });
    } else {
      if (id === profile || !current.members.has(id)) return error(404, "party_member_not_found");
      if (action === "kick") leave(current, id, time, profile);
      else revise(current, new Map(current.members), id, time);
    }
    return { status: 204, body: null };
  };
  partyService.prune = () => prune(now());
  return partyService;
}
