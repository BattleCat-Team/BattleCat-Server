import { randomBytes, randomUUID } from "node:crypto";

const UUID = /^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/iu;

// The native schema requires all eleven fields, an object-valued obj and exact lock casing.
export function createPartyService({
  now = Date.now,
  maxParties = 64,
  localPartyId = process.env.XD_LOCAL_PARTY_ID,
} = {}) {
  if (localPartyId !== undefined && !UUID.test(localPartyId))
    throw new Error("XD_LOCAL_PARTY_ID must be a UUID");
  const parties = new Map();
  return function partyService(method, url, profileId, rawBody) {
    const path = url.pathname;
    const create = /\/spaces\/([^/]+)\/parties$/u.exec(path);
    const list = /\/profiles\/([^/]+)\/parties$/u.exec(path);
    const byId = /\/parties\/([^/]+)(?:\/(accessTokens|members))?$/u.exec(path);
    const autoRemove = /\/profiles\/([^/]+)\/parties\/([^/]+)\/autoRemoveOnDisconnect$/u.exec(path);
    if (!create && !list && !byId && !autoRemove) return null;
    if (!profileId) return { status: 401, body: { error: "invalid_session" } };
    const time = now();
    for (const [id, record] of parties) if (record.deadline <= time) parties.delete(id);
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
      const existing = localPartyId && parties.get(localPartyId);
      if (existing?.party.ownerProfileId === owner) return { status: 200, body: existing.party };
      if (parties.size >= maxParties) return { status: 503, body: { error: "party_capacity" } };
      const deadline = time + 3_600_000;
      const party = {
        partyId: (!existing && localPartyId) || randomUUID(), ownerProfileId: owner, spaceId: create[1],
        groupId: randomUUID(), obj: input.obj ?? {},
        createdAt: new Date(time).toISOString(), lastModifiedAt: new Date(time).toISOString(),
        // The native parser expects a string, not a JSON number.
        lockState: "Unlocked", expiresAt: new Date(deadline).toISOString(), revision: "1",
        crossPlayEnabled: input.options?.crossPlayEnabled === true,
      };
      parties.set(party.partyId, { party, deadline, token: null });
      return { status: 200, body: party };
    }
    if (list && method === "GET") {
      const space = url.searchParams.get("spaceId");
      const rows = [...parties.values()].map(r => r.party)
        .filter(p => p.ownerProfileId === list[1] && (!space || p.spaceId === space));
      const offset = Math.max(0, Number.parseInt(url.searchParams.get("offset") ?? "0", 10) || 0);
      const limit = Math.min(64, Math.max(0, Number.parseInt(url.searchParams.get("limit") ?? "20", 10) || 0));
      return { status: 200, body: { parties: rows.slice(offset, offset + limit) } };
    }
    if (!byId && !autoRemove) return { status: 405, body: { error: "unsupported_party_method" } };
    const record = parties.get(autoRemove ? autoRemove[2] : byId[1]);
    if (!record) return { status: 404, body: { error: "party_not_found" } };
    if (record.party.ownerProfileId !== profileId) return { status: 403, body: { error: "party_owner_required" } };
    if (autoRemove) {
      if (autoRemove[1] !== profileId) return { status: 403, body: { error: "party_owner_required" } };
      if (method !== "PUT") return { status: 405, body: { error: "unsupported_party_method" } };
      if (input.spaceId !== record.party.spaceId || !Array.isArray(input.applicationIds) ||
          input.applicationIds.length > 64 || input.applicationIds.some(id => typeof id !== "string" || !UUID.test(id)))
        return { status: 400, body: { error: "invalid_auto_remove_registration" } };
      record.autoRemove = { spaceId: input.spaceId, applicationIds: [...new Set(input.applicationIds)] };
      return { status: 200, body: record.autoRemove };
    }
    if (method === "GET" && !byId[2]) return { status: 200, body: record.party };
    if (method === "DELETE" && !byId[2]) {
      parties.delete(byId[1]); return { status: 204, body: null };
    }
    if (method === "GET" && byId[2] === "members") {
      return { status: 200, body: { members: [{
        profileId, obj: {}, addedAt: record.party.createdAt,
        lastModifiedAt: record.party.lastModifiedAt, revision: record.party.revision,
      }] } };
    }
    if (method === "POST" && byId[2] === "accessTokens") {
      record.token ??= randomBytes(32).toString("base64url");
      return { status: 200, body: {
        accessToken: record.token, createdAt: record.party.createdAt,
        expiresAt: record.party.expiresAt,
      } };
    }
    return { status: 405, body: { error: "unsupported_party_method" } };
  };
}
