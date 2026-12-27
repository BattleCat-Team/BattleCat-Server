// UbiServices handlers return { status, body, headers? }; the router handles unknown routes.
import { createHash } from "node:crypto";
import { gzipSync } from "node:zlib";
import { AuthError } from "../auth/service.js";
import ubi from "../ubi.cjs";
import { applicationParameters, spaceParameters } from "./config.js";

const ok = (body, headers) => ({ status: 200, body, ...(headers ? { headers } : {}) });
const noContent = () => ({ status: 204, body: null });
const groups = (url) => (url.searchParams.get("parameterGroups") ?? "").split(",").filter(Boolean);

// LocalizationClient inflates these bytes itself; this is not HTTP Content-Encoding.
const LOCALIZATION_FILE = gzipSync(Buffer.from(JSON.stringify({ spaceId: ubi.SPACE_ID, localizedStrings: [] }), "utf8"));
const LOCALIZATION_PATH = "/revival/localization/file";

function player({ identity }) {
  if (!identity) throw new AuthError(401, "invalid_session", "Connect through the launcher before starting the game.");
  return identity;
}

function preferences([, profileId], request) {
  if (player(request).userId !== profileId.toLowerCase())
    throw new AuthError(403, "wrong_profile", "This session belongs to a different profile.");
  return ok({ crossPlayEnabled: ubi.CROSSPLAY_ENABLED, lastModifiedAt: ubi.ubiTime() });
}

// The native parser requires all three collection fields.
const EVENT_DEFINITIONS = {
  attributes: [
    { name: "absolutePlaytime", type: "double", isOptional: true },
    { name: "relativePlaytime", type: "double", isOptional: true },
  ],
  compositions: [{ name: "player.stats.playtime", type: "standard", typeAttributes: [],
    customAttributes: ["absolutePlaytime", "relativePlaytime"] }],
  signals: [],
};

// Event config requires sendPeriodSeconds and a nonempty type set.
const EVENT_CONFIG = {
  publicConfig: { sendPeriodSeconds: 60, playtimeEventPeriodSeconds: 60, hmacEnabled: false },
  types: ["player.stats.playtime"],
};

const UUID = "[0-9a-fA-F]{8}(?:-[0-9a-fA-F]{4}){3}-[0-9a-fA-F]{12}";
const PROFILE_ID = new RegExp(`^${UUID}$`, "u");
const COMMUNICATION_CONSENT = "8212886d-abfa-49fb-b95f-169122881030";

function requestedProfiles(url, ...keys) {
  const ids = keys.flatMap(key => url.searchParams.getAll(key)).flatMap(value => value.split(","));
  if (ids.length > 100 || !ids.every(id => PROFILE_ID.test(id)))
    throw new AuthError(400, "invalid_profiles", "Expected a list of profile IDs.");
  return new Set(ids.map(id => id.toLowerCase()));
}

function profiles(_, request, auth) {
  player(request);
  const kind = auth.mode === "open" ? "open" : "account";
  const profiles = [];
  for (const id of requestedProfiles(request.url, "profileId", "userId")) {
    const account = auth.findAccount(id);
    if (account && !account.banned && account.kind === kind) profiles.push({
      profileId: id, userId: id, platformType: "uplay", idOnPlatform: id, nameOnPlatform: account.username,
    });
  }
  return ok({ profiles });
}

async function relationshipsFor(userId, auth, federationClient) {
  if (federationClient?.effectiveSync?.friends) {
    try {
      const remote = await federationClient.fetchFriends(userId);
      if (Array.isArray(remote?.relationships)) return remote.relationships;
    } catch { /* fall back to local relationships */ }
  }
  return auth.relationships(userId);
}

async function onlineStatuses(_, request, auth, federationClient) {
  const { userId } = player(request);
  const ids = requestedProfiles(request.url, "userIds");
  const visible = new Set([userId]);
  const rels = await relationshipsFor(userId, auth, federationClient);
  const centralOnline = new Set();
  for (const { id, accepted, centralOnline: online } of rels) {
    if (accepted) {
      visible.add(id);
      if (online) centralOnline.add(id);
    }
  }
  const onlineStatuses = [];
  for (const id of ids) if (visible.has(id)) {
    const connections = auth.gameConnections(id);
    const online = connections.length > 0 || centralOnline.has(id);
    onlineStatuses.push({ userId: id, onlineStatus: online ? "online" : "offline", manuallySet: false, connections });
  }
  return ok({ onlineStatuses }, { "cache-control": "no-store" });
}

async function friends([, profileId], request, auth, federationClient) {
  const { userId } = player(request);
  if (userId !== profileId.toLowerCase())
    throw new AuthError(403, "wrong_profile", "This session belongs to a different profile.");
  const rels = await relationshipsFor(userId, auth, federationClient);
  return ok({ friends: rels.map(({ id, requesterId, accepted, lastModifiedAt }) => ({
    pid: id,
    state: accepted ? "Friends" : requesterId === userId ? "PendingSentInvite" : "PendingReceivedInvite",
    lastModified: ubi.ubiTime(lastModifiedAt),
  })) }, { "cache-control": "no-store" });
}

async function sendFriendInvites([, profileId], request, auth, federationClient) {
  const { userId } = player(request);
  if (userId !== profileId.toLowerCase())
    throw new AuthError(403, "wrong_profile", "This session belongs to a different profile.");
  let payload;
  try { payload = typeof request.body === "object" && !Buffer.isBuffer(request.body) ? request.body : JSON.parse(String(request.body ?? "")); }
  catch { throw new AuthError(400, "invalid_body", "Expected a JSON request body."); }
  const list = payload?.friends;
  if (!Array.isArray(list) || list.length > 50 || !list.every((id) => typeof id === "string" && PROFILE_ID.test(id)))
    throw new AuthError(400, "invalid_friends", "Expected a list of profile IDs.");
  const failures = [];
  const useCentral = Boolean(federationClient?.effectiveSync?.friends);
  for (const raw of list) {
    const target = raw.toLowerCase();
    if (useCentral) {
      try { await federationClient.friendAction(userId, target, "send"); }
      catch (err) { failures.push({ pid: target, errorCode: 1000, message: err.code ?? err.message }); }
    } else {
      const err = auth.changeFriendship(userId, target, "send");
      if (err) failures.push({ pid: target, errorCode: 1000, message: err });
    }
  }
  return ok({ failures }, { "cache-control": "no-store" });
}

/// [method, path pattern, handler(match, request)]; the first match answers.
const ROUTES = [
  ["GET", /\/applications\/[^/]+\/parameters$/u, (_, { url }) => ok(applicationParameters(groups(url)))],
  ["GET", /\/spaces\/[^/]+\/parameters$/u, (_, { url, headers, identity }, auth) => {
    const attachmentsUnlocked = Boolean(identity && auth?.hasAttachmentsUnlocked?.(identity.userId));
    return ok(spaceParameters(groups(url), headers["ubi-appbuildid"], { attachmentsUnlocked }));
  }],
  ["GET", /\/spaces\/[^/]+\/eventsDefinitions$/u, () => ok(EVENT_DEFINITIONS)],
  ["GET", /(?:\/spaces\/[^/]+)?\/configs\/events$/u, () => ok(EVENT_CONFIG)],
  ["GET", /\/localization\/all$/u, (_, { headers }) => ok({
    // Localization metadata must contain getUrl or the SDK retries until it times out.
    getUrl: `https://127.0.0.1${LOCALIZATION_PATH}`,
    getUrlExpiresAt: ubi.ubiTime(Date.now() + 24 * 60 * 60 * 1000),
    localeCode: headers["ubi-localecode"] ?? "en-US",
    md5: createHash("md5").update(LOCALIZATION_FILE).digest("hex"),
    spaceRevision: 1,
    revision: 1,
  })],
  ["GET", new RegExp(`^${LOCALIZATION_PATH}$`, "u"), () => ok(LOCALIZATION_FILE, { "content-type": "application/octet-stream" })],

  ["GET", new RegExp(`/users/(${UUID})$`, "u"), ([, userId], request) => {
    // A single-user lookup returns user fields directly, not a profiles envelope.
    const { name } = player(request);
    return ok({ userId, profileId: userId, username: name, nameOnPlatform: name, country: "US", preferredLanguage: "en-US" });
  }],
  ["GET", /^\/v3\/profiles$/u, profiles],
  ["GET", /^\/v\d+\/users\/onlineStatuses$/u, onlineStatuses],
  ["GET", new RegExp(`^/v\\d+/profiles/(${UUID})/friends$`, "u"), friends],
  ["POST", new RegExp(`^/v\\d+/profiles/(${UUID})/friends$`, "u"), sendFriendInvites],
  // Social actions stay disabled in the client until the standard preferences request completes.
  ["GET", new RegExp(`^/v\\d+/profiles/(${UUID})/(?:playerPreferences|preferences)/standard$`, "u"), preferences],
  ["PUT", new RegExp(`^/v\\d+/profiles/(${UUID})/(?:playerPreferences|preferences)/standard$`, "u"), preferences],
  ["PATCH", new RegExp(`^/v\\d+/profiles/(${UUID})/(?:playerPreferences|preferences)/standard$`, "u"), preferences],
  ["DELETE", new RegExp(`^/v\\d+/profiles/(${UUID})/(?:playerPreferences|preferences)/standard$`, "u"), preferences],
  ["GET", /^\/v2\/consents\/acceptances$/u, (_, request, auth) => {
    player(request);
    const { searchParams } = request.url;
    const profiles = (searchParams.get("targetProfileIds") ?? "").split(",");
    if (profiles.length > 100 || !profiles.every((id) => PROFILE_ID.test(id)))
      throw new AuthError(400, "invalid_profiles", "Expected a list of profile IDs.");
    if (!(searchParams.get("consentIds") ?? "").split(",").includes(COMMUNICATION_CONSENT))
      return ok({ acceptances: {} });
    const targetProfiles = Object.fromEntries([...new Set(profiles.map((id) => id.toLowerCase()))].map((id) => {
      const account = auth.findAccount(id);
      return [id, { consented: Boolean(account && !account.banned) }];
    }));
    return ok({ acceptances: { [COMMUNICATION_CONSENT]: { targetProfiles } } });
  }],
  ["GET", new RegExp(`^/v2/profiles/(${UUID})/consents$`, "u"), ([, profileId], request) => {
    if (player(request).userId !== profileId.toLowerCase())
      throw new AuthError(403, "wrong_profile", "This session belongs to a different profile.");
    const ids = request.url.searchParams.get("consentIds");
    return ok({ consents: ids === null || ids.split(",").includes(COMMUNICATION_CONSENT) ? {
      [COMMUNICATION_CONSENT]: {
        displayValues: {
          name: "Communication",
          description: "Communication on this BattleCat server.",
          consentValue: { name: "Public", description: "Communication with players in the match." },
        },
        consentValue: "public",
      },
    } : {} });
  }],
  ["GET", /\/profiles\/[^/]+\/privileges$/u, (_, { url }) => {
    // Privilege IDs come from the request; the native GUID parser rejects text labels.
    const ids = url.searchParams.getAll("privilegeIds").flatMap((value) => value.split(","))
      .map((value) => value.trim()).filter((value) => PROFILE_ID.test(value));
    const lastModifiedAt = ubi.ubiTime();
    const reasonId = "7a0c7a33-51d7-4630-89cf-9fdc4b80c624";
    const displayValues = { name: "Local access", description: "Enabled by BattleCat" };
    return ok({ privileges: Object.fromEntries([...new Set(ids)].map((id) => [id, {
      computedValue: { isGranted: true, reasonId }, displayValues, lastModifiedAt,
      // Season 3 accepts the computed grant with an empty policy history.
      reasons: [],
    }])) });
  }],
  ["GET", new RegExp(`^/v1/profiles/(${UUID})/playerPreferences/standard$`, "u"), ([, profileId], request) => {
    if (player(request).userId !== profileId.toLowerCase())
      throw new AuthError(403, "wrong_profile", "This session belongs to a different profile.");
    return ok({ crossPlayEnabled: true, lastModifiedAt: ubi.ubiTime() });
  }],
  // Fabricated populations trigger a notification join that never completes; return none.
  ["GET", /\/populations?$/u, () => ok({ populations: [] })],
  ["PUT", /\/populations\/data$/u, () => ok({ populations: [] })],

  ["GET", /\/spaces\/[^/]+\/configs\/primarystore$/u, () => ok({ mappings: [] })],
  ["DELETE", /\/inventory\/expiredDetails$/u, noContent],
  ["GET", /\/spaces\/[^/]+\/battlepasses\/seasons(?:\/all)?$/u, () => ok({ seasons: [] })],
  // A missing progressions array makes the SDK reparse forever and starve later jobs.
  ["GET", /\/profiles\/[^/]+\/battlepasses\/seasons$/u, () => ok({ progressions: [] })],

  // Notifications: a PATCH acknowledgement must be 204; the SDK reads a 200 object as an error.
  ["PATCH", /\/profiles\/connections\/[^/]+$/u, noContent],
];

/// The response for a known endpoint, or null. `request`: { method, url, headers, body, identity }.
export function ubiservicesResponse(request, auth, federationClient = null) {
  for (const [method, pattern, handle] of ROUTES) {
    if (method !== request.method) continue;
    const match = pattern.exec(request.url.pathname);
    if (match) return handle(match, request, auth, federationClient);
  }
  return null;
}
