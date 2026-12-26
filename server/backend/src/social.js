import { createHash } from "node:crypto";
import { bearer } from "./auth/routes.js";
import { UUID } from "./parties.js";
import ubi from "./ubi.cjs";

const PREFIX = "/revival/v1/social";
const FRIEND_ACTIONS = new Set(["send", "accept", "decline", "cancel", "remove"]);
const PARTY_ACTIONS = new Set(["create", "invite", "accept", "decline", "cancel", "leave", "kick", "promote"]);
const messages = Object.freeze({
  invalid_search: "Enter a player name.",
  incoming_request_exists: "This player already sent you a request. Accept it in Friend requests.",
  player_not_found: "That player is unavailable.",
  request_not_found: "That friend request is no longer available.",
  invalid_relationship_state: "The friendship or request has already changed.",
  friend_limit: "One of these players has reached the friend and request limit.",
  player_offline: "Both players need to be online in the same game version.",
  invite_not_found: "That party invite is no longer available.",
  invite_resolved: "That invitation has already been resolved.",
  invite_limit: "This party has reached its invitation limit. Try again after existing invites expire.",
  party_unavailable: "That party is unavailable or full.",
  party_not_found: "The party is no longer available.",
  party_full: "The party is full.",
  leave_current_party: "Leave your current party before joining this one.",
  party_owner_required: "Only the party leader can do that.",
  friend_not_found: "Only friends can be invited.",
  friendship_ended: "The sender is no longer on your friends list.",
});
const error = (status, code) => ({ status, body: { error: code, message: messages[code] } });

export function isSocialPath(pathname) {
  return pathname === PREFIX || pathname.startsWith(PREFIX + "/");
}

// The Ubisoft Connect friend list names accounts by user ID, which must differ from the profile ID: the client
// files that list under the same identity type as match players, and a shared value hides the player in a match.
export function connectUserId(profile) {
  const hex = createHash("sha256").update(`ubisoft-connect-user:${profile}`).digest("hex");
  return `${hex.slice(0, 8)}-${hex.slice(8, 12)}-4${hex.slice(13, 16)}-8${hex.slice(17, 20)}-${hex.slice(20, 32)}`;
}

export async function socialSnapshot(auth, parties, profile, build, federationClient = null) {
  const { party, invites } = parties.snapshot(profile, ubi.SPACE_ID, build);
  const friends = [], requests = [];
  let rels;
  if (federationClient?.effectiveSync?.friends) {
    try {
      const remote = await federationClient.fetchFriends(profile);
      rels = Array.isArray(remote?.relationships) ? remote.relationships : [];
    } catch {
      rels = auth.relationships(profile);
    }
  } else {
    rels = auth.relationships(profile);
  }
  for (const { id, username, requesterId, accepted, centralOnline } of rels) {
    if (accepted) friends.push({ id, userId: connectUserId(id), username,
      online: Boolean(centralOnline) || auth.activeBuilds().some(b => auth.isPlaying(id, b)),
      sameBuild: auth.isPlaying(id, build) });
    else requests.push({ id, username, direction: requesterId === profile ? "outgoing" : "incoming" });
  }
  const snapshot = { playing: auth.isPlaying(profile, build), friends, requests, party: party && { ...party, members: party.members.map(id =>
    ({ id, username: auth.findAccount(id)?.username ?? id, online: auth.isPlaying(id, build) })) },
    invites: invites.map(invite => ({ ...invite,
      direction: invite.to === profile ? "incoming" : "outgoing",
      username: auth.findAccount(invite.to === profile ? invite.from : invite.to)?.username ?? null,
    })) };
  const revision = createHash("sha256").update(JSON.stringify(snapshot)).digest("base64url");
  return { revision, ...snapshot };
}

export async function handleSocialRequest({ auth, parties, method, url, headers, body, federationClient = null }) {
  if (!auth) return error(503, "authentication_unavailable");
  const { user } = auth.session(bearer(headers));
  const route = url.pathname.slice(PREFIX.length);
  const useCentralFriends = Boolean(federationClient?.effectiveSync?.friends);
  if (method === "GET" && route === "/search") {
    const query = url.searchParams.get("q")?.trim() ?? "";
    if (!query || Buffer.byteLength(query) > 64 || /\p{Cc}/u.test(query)) return error(400, "invalid_search");
    if (useCentralFriends) {
      const remote = await federationClient.searchFriends(user.id, query);
      return { status: 200, body: { players: remote.players ?? [] } };
    }
    return { status: 200, body: { players: auth.searchPlayers(user.id, query) } };
  }
  // The in-game client does not name its build; it is the one the player has a game session on.
  const build = url.searchParams.get("build") ?? auth.activeBuilds().find(b => auth.isPlaying(user.id, b)) ?? null;
  if (build !== null && !auth.activeBuilds().includes(build)) return error(400, "unsupported_build");
  if (method === "GET" && route === "/snapshot") {
    const snapshot = await socialSnapshot(auth, parties, user.id, build, federationClient);
    const etag = `"${snapshot.revision}"`;
    return headers["if-none-match"] === etag ? { status: 304, body: null, headers: { etag } }
      : { status: 200, body: snapshot, headers: { etag } };
  }
  const action = /^\/(friends|party)\/([a-z]+)$/u.exec(route);
  if (!action) return error(404, "route_not_found");
  if (method !== "POST") return { ...error(405, "method_not_allowed"), headers: { allow: "POST" } };
  const [, resource, operation] = action;
  const friend = resource === "friends";
  if (!(friend ? FRIEND_ACTIONS : PARTY_ACTIONS).has(operation)) return error(404, "route_not_found");
  if (!/^application\/json(?:\s*;.*)?$/iu.test(headers["content-type"] ?? "")) return error(415, "unsupported_media_type");
  let input;
  try { input = JSON.parse(new TextDecoder("utf-8", { fatal: true }).decode(body)); }
  catch { return error(400, "invalid_json"); }
  const needsId = operation !== "leave" && operation !== "create";
  if (!input || typeof input !== "object" || Array.isArray(input) ||
      Object.keys(input).length !== Number(needsId) || (needsId && (typeof input.id !== "string" || !UUID.test(input.id))))
    return error(400, "invalid_request");
  const id = input.id?.toLowerCase();
  if (!friend) {
    if (!build) return error(400, "build_required");
    const result = parties.action(user.id, ubi.SPACE_ID, build, operation, id);
    return result.body?.error ? error(result.status, result.body.error) : result;
  }
  if (useCentralFriends) {
    const remote = await federationClient.fetchFriends(user.id);
    const rels = Array.isArray(remote?.relationships) ? remote.relationships : [];
    const target = rels.find(other => connectUserId(other.id) === id)?.id ?? id;
    try {
      await federationClient.friendAction(user.id, target, operation);
      return { status: 204, body: null };
    } catch (err) {
      const code = err.code ?? "player_not_found";
      return error(err.status ?? (code.endsWith("_not_found") ? 404 : 409), code);
    }
  }
  // UPC_FriendRemove names the friend by the user ID it was listed under.
  const target = auth.relationships(user.id).find(other => connectUserId(other.id) === id)?.id ?? id;
  const failure = auth.changeFriendship(user.id, target, operation);
  if (failure) return error(failure.endsWith("_not_found") ? 404 : 409, failure);
  return { status: 204, body: null };
}
