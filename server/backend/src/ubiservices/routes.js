// UbiServices endpoints the game's SDK requests. Each route returns { status, body, headers? };
// comments record client requirements found while reconstructing them. Unknown requests are
// answered by the router (discovery mode).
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

/// Catalog data is base64 gzip of an object whose items/offers member is an array.
function catalog(kind) {
  const payload = JSON.stringify({ [kind]: [] });
  return ok({
    [kind === "items" ? "compressedItems" : "compressedOffers"]: gzipSync(Buffer.from(payload, "utf8")).toString("base64"),
    lastModified: ubi.ubiTime(),
    sha256: createHash("sha256").update(payload, "utf8").digest("hex"),
    md5: createHash("md5").update(payload, "utf8").digest("hex"),
  });
}

/// The game's own identity; these endpoints describe the signed-in player.
function player({ identity }) {
  if (!identity) throw new AuthError(401, "invalid_session", "Connect through the launcher before starting the game.");
  return identity;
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

/// [method, path pattern, handler(match, request)]; the first match answers.
const ROUTES = [
  // Configuration.
  ["GET", /\/applications\/[^/]+\/parameters$/u, (_, { url }) => ok(applicationParameters(groups(url)))],
  ["GET", /\/spaces\/[^/]+\/parameters$/u, (_, { url }) => ok(spaceParameters(groups(url)))],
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

  // Player profile.
  ["GET", new RegExp(`/users/(${UUID})$`, "u"), ([, userId], request) => {
    // A single-user lookup returns user fields directly, not a profiles envelope.
    const { name } = player(request);
    return ok({ userId, profileId: userId, username: name, nameOnPlatform: name, country: "US", preferredLanguage: "en-US" });
  }],
  ["GET", /\/profiles\/[^/]+\/friends$/u, () => ok({ friends: [] })],
  ["GET", /\/profiles\/[^/]+\/privileges$/u, (_, { url }) => {
    // Privilege IDs come from the request; the native GUID parser rejects text labels.
    const ids = url.searchParams.getAll("privilegeIds").flatMap((value) => value.split(","))
      .map((value) => value.trim()).filter((value) => new RegExp(`^${UUID}$`, "u").test(value));
    const lastModifiedAt = ubi.ubiTime();
    const reasonId = "7a0c7a33-51d7-4630-89cf-9fdc4b80c624";
    const displayValues = { name: "Local access", description: "Enabled by the local revival server" };
    return ok({ privileges: Object.fromEntries([...new Set(ids)].map((id) => [id, {
      computedValue: { isGranted: true, reasonId }, displayValues, lastModifiedAt,
      reasons: [{ reasonId, displayValues, isDefault: true, isGranted: true, lastModifiedAt }],
    }])) });
  }],
  // FirstBoot requires the collection envelope even when no shared entities exist.
  ["GET", /\/profiles\/entities$/u, () => ok({ entities: [] })],
  // Fabricated populations trigger a notification join that never completes; return none.
  ["GET", /\/populations?$/u, () => ok({ populations: [] })],
  ["PUT", /\/populations\/data$/u, () => ok({ populations: [] })],

  // Store, inventory and progression.
  ["GET", /\/spaces\/[^/]+\/configs\/primarystore$/u, () => ok({ mappings: [] })],
  ["GET", /\/spaces\/[^/]+\/(items|offers)\/all$/u, ([, kind]) => catalog(kind)],
  ["GET", /\/profiles\/[^/]+\/inventory$/u, () => ok({ items: [] })],
  ["DELETE", /\/inventory\/expiredDetails$/u, noContent],
  ["GET", /\/spaces\/[^/]+\/battlepasses\/seasons(?:\/all)?$/u, () => ok({ seasons: [] })],
  // A missing progressions array makes the SDK reparse forever and starve later jobs.
  ["GET", /\/profiles\/[^/]+\/battlepasses\/seasons$/u, () => ok({ progressions: [] })],

  // Notifications: a PATCH acknowledgement must be 204; the SDK reads a 200 object as an error.
  ["PATCH", /\/profiles\/connections\/[^/]+$/u, noContent],
];

/// The response for a known endpoint, or null. `request`: { method, url, headers, body, identity }.
export function ubiservicesResponse(request) {
  for (const [method, pattern, handle] of ROUTES) {
    if (method !== request.method) continue;
    const match = pattern.exec(request.url.pathname);
    if (match) return handle(match, request);
  }
  return null;
}
