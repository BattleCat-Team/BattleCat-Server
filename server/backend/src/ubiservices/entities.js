// Profile saves, including the first-boot accessibility flag.
import ubi from "../ubi.cjs";

const ENTITIES = /^\/v\d+\/profiles\/entities(?:\/([0-9a-fA-F]{8}(?:-[0-9a-fA-F]{4}){3}-[0-9a-fA-F]{12}))?$/u;
const MAX_TEXT = 128;
const MAX_LIMIT = 100;

const text = (value) => typeof value === "string" && value.length > 0 && value.length <= MAX_TEXT;
const object = (value) => value !== null && typeof value === "object" && !Array.isArray(value);
const tagList = (value) => Array.isArray(value) && value.length <= 32 && value.every(text);

// The SDK parser requires every field but extendedStorage; without editable it drops the entity.
function view(row) {
  return {
    entityId: row.id, profileId: row.profile_id, spaceId: row.space_id, type: row.type, name: row.name,
    tags: JSON.parse(row.tags), obj: JSON.parse(row.obj), revision: row.revision,
    lastModified: ubi.ubiTime(row.updated_at * 1000), editable: true,
  };
}

function count(value, fallback, maximum) {
  if (value === null) return fallback;
  const number = Number(value);
  return Number.isSafeInteger(number) && number >= 0 ? Math.min(number, maximum) : null;
}

export function createEntityService(auth) {
  return function entityService(method, url, identity, rawBody) {
    const match = ENTITIES.exec(url.pathname);
    if (!match) return null;
    const [, entityId] = match;
    if (method === "GET" && !entityId) {
      // FirstBoot requires the collection envelope, also before a game identity exists.
      if (!identity) return { status: 200, body: { entities: [] } };
      const offset = count(url.searchParams.get("offset"), 0, Number.MAX_SAFE_INTEGER);
      const limit = count(url.searchParams.get("limit"), MAX_LIMIT, MAX_LIMIT);
      if (offset === null || limit === null) return { status: 400, body: { error: "invalid_paging" } };
      const type = url.searchParams.get("type");
      const rows = auth.listEntities(identity.userId, url.searchParams.get("spaceId") ?? "")
        .filter((row) => type === null || row.type === type);
      return { status: 200, body: { entities: rows.slice(offset, offset + limit).map(view) } };
    }
    if (!identity) return { status: 401, body: { error: "invalid_session" } };
    if (method === "DELETE" && entityId)
      return auth.deleteEntity(entityId, identity.userId) ? { status: 204, body: null } : { status: 404, body: { error: "entity_not_found" } };
    if (!(method === "POST" && !entityId) && !(method === "PUT" && entityId)) return { status: 405, body: { error: "method_not_allowed" } };
    let input;
    try { input = JSON.parse(rawBody?.toString("utf8") || "{}"); }
    catch { return { status: 400, body: { error: "invalid_json" } }; }
    if (!object(input) || !object(input.obj) || (input.tags !== undefined && !tagList(input.tags)))
      return { status: 400, body: { error: "invalid_entity" } };
    const tags = JSON.stringify(input.tags ?? []);
    const obj = JSON.stringify(input.obj);
    if (Buffer.byteLength(obj) > 65_536) return { status: 413, body: { error: "entity_too_large" } };
    if (method === "PUT") {
      const row = auth.updateEntity(entityId, identity.userId, { tags, obj });
      return row ? { status: 200, body: view(row) } : { status: 404, body: { error: "entity_not_found" } };
    }
    if (input.profileId !== identity.userId) return { status: 403, body: { error: "foreign_profile" } };
    if (!text(input.spaceId) || !text(input.type) || !text(input.name)) return { status: 400, body: { error: "invalid_entity" } };
    const existing = auth.listEntities(identity.userId, input.spaceId);
    if (existing.length >= 256 && !existing.some(e => e.type === input.type && e.name === input.name))
      return { status: 429, body: { error: "entity_limit" } };
    const row = auth.saveEntity({ profileId: identity.userId, spaceId: input.spaceId, type: input.type, name: input.name, tags, obj });
    return { status: 200, body: view(row) };
  };
}
