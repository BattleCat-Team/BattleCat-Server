import { createHash, randomUUID } from "node:crypto";
import { gzipSync } from "node:zlib";

const SPACE_ID = "30101a43-422c-4c6b-ab19-e6ea319a5dfa";
const DEFAULT_APP_ID = "66333333-e688-4d1f-b693-39267e890df2";

// The SDK expects ISO-8601 timestamps with seven fractional digits.
function ubiTime(offsetMs = 0) {
  const d = new Date(Date.now() + offsetMs);
  const iso = d.toISOString();
  return iso.replace(/\.(\d{3})Z$/u, (_m, ms) => `.${ms}0000Z`);
}

// LocalizationClient inflates these bytes itself; this is not HTTP Content-Encoding.
const LOCAL_LOCALIZATION_FILE = gzipSync(Buffer.from(JSON.stringify({
  spaceId: SPACE_ID, localizedStrings: [],
}), "utf8"));

function b64url(value) {
  const s = typeof value === "string" ? value : JSON.stringify(value);
  return Buffer.from(s, "utf8")
    .toString("base64")
    .replace(/\+/gu, "-")
    .replace(/\//gu, "_")
    .replace(/=+$/u, "");
}

function b64urlToJson(segment) {
  try {
    const b = Buffer.from(segment.replace(/-/gu, "+").replace(/_/gu, "/"), "base64");
    return JSON.parse(b.toString("utf8"));
  } catch {
    return null;
  }
}

function identityFromAuth(headers) {
  const auth = String(headers.authorization ?? "");
  const m = /t=([A-Za-z0-9._-]+)/u.exec(auth);
  let userId = "c0d3c0d3-c0d3-c0d3-c0d3-c0d3c0d3c0d3";
  let name = "XDefiantPlayer";
  let sessionId = null;
  if (m) {
    const parts = m[1].split(".");
    if (parts.length >= 2) {
      const p = b64urlToJson(parts[1]);
      if (p) {
        userId = p.userId ?? p.profileId ?? userId;
        name = p.nameOnPlatform ?? name;
        sessionId = p.sessionId ?? null;
      }
    }
  }
  return { userId, name, sessionId: sessionId ?? randomUUID() };
}

function appBuildIdFrom(headers) {
  const value = String(headers["ubi-appbuildid"] ?? "");
  return /^[A-Za-z0-9_.-]{1,64}$/u.test(value) ? value : null;
}

// Synthetic bootstrap ticket with a placeholder signature, not verified authentication.
function makeSessionTicket(id, appId, appBuildId = null) {
  const now = Math.floor(Date.now() / 1000);
  const header = { alg: "RS256", typ: "JWT", ver: "1" };
  const payload = {
    userId: id.userId,
    profileId: id.userId,
    idOnPlatform: id.userId,
    nameOnPlatform: id.name,
    sessionId: id.sessionId,
    spaceId: SPACE_ID,
    appId,
    platformType: "uplay",
    env: "prod",
    iat: now,
    nbf: now,
    exp: now + 24 * 3600,
    iss: "public-ubiservices",
    ...(appBuildId ? { appBuildId } : {}),
  };
  return `${b64url(header)}.${b64url(payload)}.${b64url("xdefiantrevival-session-sig")}`;
}

function sessionBody(headers, appId, createSession = true, clientIp = "127.0.0.1") {
  const identity = identityFromAuth(headers);
  // Use a new session ID; reusing the player ID makes the SDK misidentify the exchange.
  const id = {
    ...identity,
    sessionId: createSession ? randomUUID() : identity.sessionId,
  };
  const ticket = makeSessionTicket(id, appId, appBuildIdFrom(headers));
  const body = {
    platformType: "uplay",
    ticket,
    twoFactorAuthenticationTicket: null,
    profileId: id.userId,
    userId: id.userId,
    // First-party sign-in requires a nonempty idOnPlatform equal to the account ID.
    idOnPlatform: id.userId,
    nameOnPlatform: id.name,
    environment: "Prod",
    expiration: ubiTime(24 * 3600 * 1000),
    spaceId: SPACE_ID,
    clientIp,
    clientIpCountry: "US",
    serverTime: ubiTime(0),
    sessionId: id.sessionId,
    sessionKey: Buffer.from(randomUUID()).toString("base64"),
    rememberMeTicket: null,
  };
  const respHeaders = { "Ubi-SessionId": id.sessionId };
  return { status: 200, body, headers: respHeaders };
}

const HTTP_BASE = "https://{env}public-ubiservices.ubi.com/{version}";
// This notification DNS path bypasses the redirect hook; use loopback explicitly.
const WS_URL = "wss://127.0.0.1:8443/v1/websocket";
const SDK_CLIENT_URLS = {
  websocketNotifications: WS_URL,
  websocketServer: "wss://127.0.0.1:8443",
  connections: `${HTTP_BASE}/profiles/{profileId}/connections`,
  allConnections: `${HTTP_BASE}/profiles/connections`,
  eventsDefinitions: `${HTTP_BASE}/spaces/{spaceId}/eventsDefinitions`,
  configsEvents: `${HTTP_BASE}/spaces/{spaceId}/configs/events`,
  profilesMeEvents: `${HTTP_BASE}/profiles/me/events`,
  profilesNotifications: `${HTTP_BASE}/profiles/{profileId}/notifications`,
  profilesNotificationsBatch: `${HTTP_BASE}/profiles/{profileId}/notifications/batch`,
  usersMeOnlineStatuses: `${HTTP_BASE}/users/me/onlineStatuses`,
  usersMeOnlineStatusesManualStatus: `${HTTP_BASE}/users/me/onlineStatuses/manualStatus`,
  usersOnlineStatuses: `${HTTP_BASE}/users/onlineStatuses`,
  populations: `${HTTP_BASE}/profiles/me/populations`,
  profiles: `${HTTP_BASE}/profiles`,
  profilesEntities: `${HTTP_BASE}/profiles/entities`,
  profilesExternal: `${HTTP_BASE}/profiles/external`,
  profilesFriends: `${HTTP_BASE}/profiles/{profileId}/friends`,
  // Season 2 validates this URL registry key before issuing the privilege request.
  playerPrivilegesProfile: `${HTTP_BASE}/profiles/{profileId}/privileges`,
  profilesGroups: `${HTTP_BASE}/profiles/{profileId}/groups`,
  profilesRichPresences: `${HTTP_BASE}/profiles/{profileId}/richPresences`,
  spacesRichPresences: `${HTTP_BASE}/spaces/{spaceId}/richPresences`,
  profilesParties: `${HTTP_BASE}/profiles/{profileId}/parties`,
  spacesParties: `${HTTP_BASE}/spaces/{spaceId}/parties`,
  personaProfile: `${HTTP_BASE}/profiles/{profileId}/persona`,
  personaSpace: `${HTTP_BASE}/spaces/{spaceId}/persona`,
  news: `${HTTP_BASE}/news`,
  spacesNews: `${HTTP_BASE}/spaces/{spaceId}/news`,
  policies: `${HTTP_BASE}/policies`,
  usersPolicies: `${HTTP_BASE}/users/{userId}/policies`,
  localization: `${HTTP_BASE}/localization`,
  localizationAll: `${HTTP_BASE}/localization/all`,
  profilesReputation: `${HTTP_BASE}/profiles/{profileId}/reputation`,
  profilesInventoryPrimarystore: `${HTTP_BASE}/profiles/{profileId}/inventory/primarystore`,
  profilesMeInventoryPrimarystore: `${HTTP_BASE}/profiles/me/inventory/primarystore`,
  profilesInventory: `${HTTP_BASE}/profiles/{profileId}/inventory`,
  profilesInventoryExpiredDetails: `${HTTP_BASE}/profiles/{profileId}/inventory/expiredDetails`,
  profilesInventoryInstances: `${HTTP_BASE}/profiles/{profileId}/inventory/instances`,
  profilesInventoryReserves: `${HTTP_BASE}/profiles/{profileId}/inventory/reserves`,
  profilesInventoryTransactions: `${HTTP_BASE}/profiles/{profileId}/inventory/transactions`,
  spacesBattlepasses: `${HTTP_BASE}/spaces/{spaceId}/battlepasses`,
  // The SDK appends /all; a missing base URL produces an invalid relative request.
  spacesBattlepassesSeasons: `${HTTP_BASE}/spaces/{spaceId}/battlepasses/seasons`,
  profilesBattlepassesSeasons: `${HTTP_BASE}/profiles/{profileId}/battlepasses/seasons`,
  profilesBattlepassesSeasonsTiers: `${HTTP_BASE}/profiles/{profileId}/battlepasses/seasons/{seasonId}/tiers`,
  spacesConfigsPrimarystore: `${HTTP_BASE}/spaces/{spaceId}/configs/primarystore`,
  secondaryStoreInventoryRulesExecution: `${HTTP_BASE}/spaces/{spaceId}/inventory/rulesExecution`,
  spacesOffers: `${HTTP_BASE}/spaces/{spaceId}/offers`,
  profilesOffersDiscounts: `${HTTP_BASE}/profiles/{profileId}/offers/discounts`,
  spacesConfigsSsiRules: `${HTTP_BASE}/spaces/{spaceId}/configs/ssi/rules`,
  spacesItems: `${HTTP_BASE}/spaces/{spaceId}/items`,
  allSpacesItems: `${HTTP_BASE}/spaces/items`,
  allSpacesOffers: `${HTTP_BASE}/spaces/offers`,
  spacesConfigsSsiAttributes: `${HTTP_BASE}/spaces/{spaceId}/configs/ssi/attributes`,
  spacesConfigsSsiListsOfAttributes: `${HTTP_BASE}/spaces/{spaceId}/configs/ssi/listsOfAttributes`,
  spacesConfigsUgc: `${HTTP_BASE}/spaces/{spaceId}/configs/ugc`,
};

const GROUP_KV = {
  "us-staging": {
    // An empty Battlecat space ID prevents environment resolution.
    spaceId: SPACE_ID,
  },
  "us-sdkClientUrlsPlaceholders": {
    baseurl_aws: {
      Standard: "https://{env}public-ubiservices.ubi.com",
      China: "https://public-ubiservices.ubisoft.cn",
      China_GAAP: "https://gaap.ubiservices.ubi.com:12000",
    },
    baseurl_msr: {
      Standard: "https://msr-{env}public-ubiservices.ubi.com",
      China: "https://public-ubiservices.ubisoft.cn",
      China_GAAP: "https://gaap.ubiservices.ubi.com:12000",
    },
    baseurl_ws: {
      Standard: "wss://{env}public-ws-ubiservices.ubi.com",
      China: "wss://gaap.ubiservices.ubi.com:16000",
      China_GAAP: "wss://gaap.ubiservices.ubi.com:16000",
    },
  },
  "us-sdkClientFeaturesSwitches": {
    // Startup requires notification connection info. Keep population updates on HTTP.
    populationsAutomaticUpdate: false,
    notificationRequestConnections: true,
    notificationWebsocket: true,
    webSocketClient: true,
  },
  "us-sdkClientLogin": {
    populationHttpRequestOptimizationEnabled: true,
    populationHttpRequestOptimizationRetryCount: 0,
    populationHttpRequestOptimizationRetryTimeoutIntervalMsec: 5000,
    populationHttpRequestOptimizationRetryTimeoutIncrementMsec: 1000,
  },
  "us-sdkClientUrls": SDK_CLIENT_URLS,
  "battlecat-serverMaintenanceStatus": {
    IsServerUnderMaintenance: false,
  },
  "battlecat-serverEnvironmentSettings": {
    // Environment selection requires either a region or an explicit proxy address.
    ServerRegion: "",
    ProxylistServerAddress: "127.0.0.1:11001",
    PublicKeyStoreAddress: "127.0.0.1:11000",
    OverrideServerEnvironmentCommandLineArgsIfPresent: false,
  },
  "battlecat-microServiceKillSwitches": {
    Social: false,
    Money: false,
    Gifting: false,
    Clans: false,
  },
};

function parametersBody(_appId, groups) {
  const parameters = {};
  const wanted = groups.length ? groups : Object.keys(GROUP_KV);
  for (const group of wanted) {
    parameters[group] = {
      fields: { ...(GROUP_KV[group] ?? {}) },
      relatedPopulation: null,
    };
  }
  return { status: 200, body: { parameters } };
}

const SPACE_GROUP_KV = {
  "us-sdkClientFeaturesSwitches": {
    populationsAutomaticUpdate: false,
    notificationRequestConnections: true,
    notificationWebsocket: true,
    webSocketClient: true,
  },
  "us-GlobalSpaceConfig": {
    friendsSpaceId: SPACE_ID,
    spaceId: SPACE_ID,
  },
  // Missing playCasual switches disable casual playlists; keep debug/lock switches absent.
  "battlecat-baseFeatureSwitches": Object.fromEntries([
    "playCasual", "playShootingGallery", "playCustomMatch", "playHighlightedMode",
    "profile", "loadoutsTab", "factionTab", "challengesProfileTab", "progressionProfileTab",
    "partyManagement", "quickParty", "followSystem", "textChat", "quickChat", "pingSystem",
    "killcamReplay", "killCounter", "careerStats", "careerStatsV2", "characterSkins", "weaponSkins",
    "weaponChallenges", "dailyChallenges", "medalChallenges", "factionMastery", "factionLoadoutSelectV2",
    "detailedFactionFlow", "endOfMatchProgression", "postMatchProgressParade", "teamChange",
    "gameServerLobby", "gameServerLobbyLooping", "gameServerLobbyPreserveUIStateAcrossTransition",
    "dynamicSpawnHeading", "mantleV0", "oneShotKillsV2", "pistolSprintV2", "firebombv2", "spiderbotv2",
    "pickUpsUltra", "customizablePlayerCard", "customizableEmojis", "customizableMVPAnimations",
    "weaponMasteryV2", "weaponMasteryChallenges", "weaponMasteryUIParade", "weaponReticleCustomization",
    "prestigeSystem", "privateCustomLoadouts", "customLoadoutRules", "playScreenWithNewModeShortcut",
  ].map(name => [name, true])),
  "us-sdkClientUrls": SDK_CLIENT_URLS,
  // Verification requires a CA entity we do not serve; false selects the native bypass.
  "battlecat-keelSettings": {
    ShouldVerifyGameServerServerCertificate: false,
    // Disable the bootstrap watchdog while the post-join runtime is incomplete.
    "keel.disable_timeout": true,
  },
};

// Return every requested parameter group, even when its fields are empty.
function spaceParametersBody(url) {
  const groups = (url.searchParams.get("parameterGroups") ?? "")
    .split(",")
    .filter(Boolean);
  const parameters = {};
  for (const group of groups) {
    parameters[group] = {
      fields: { ...(SPACE_GROUP_KV[group] ?? {}) },
      relatedPopulation: null,
    };
  }
  return { status: 200, body: { parameters } };
}

function configurationBody(appId) {
  return {
    status: 200,
    body: {
      content: {
        applicationId: appId,
        spaceId: SPACE_ID,
        environment: "Prod",
        configuration: {},
      },
    },
  };
}

function policiesBody() {
  return { status: 200, body: { policies: [] } };
}

// Fabricated populations trigger a notification join that never completes; return none.
function populationsBody(_headers) {
  return {
    status: 200,
    body: { populations: [] },
  };
}

function profileBody(headers, profileId, identity) {
  const id = identity ?? identityFromAuth(headers);
  const pid = profileId ?? id.userId;
  return {
    status: 200,
    body: {
      profiles: [
        {
          profileId: pid,
          userId: pid,
          platformType: "uplay",
          idOnPlatform: pid,
          nameOnPlatform: id.name,
        },
      ],
    },
  };
}

// Single-user lookup requires user fields directly, not a profiles-list envelope.
function userBody(headers, userId, identity) {
  const id = identity ?? identityFromAuth(headers);
  const uid = userId ?? id.userId;
  return {
    status: 200,
    body: {
      userId: uid,
      profileId: uid,
      username: id.name,
      nameOnPlatform: id.name,
      country: "US",
      preferredLanguage: "en-US",
    },
  };
}

// Catalog data is base64-encoded gzip/zlib containing an items/offers object.
function catalogBody(kind) {
  // The decoded items/offers member must be an array; a bare root array fails.
  const payload = JSON.stringify({ [kind]: [] });
  return {
    status: 200,
    body: {
      [kind === "items" ? "compressedItems" : "compressedOffers"]:
        gzipSync(Buffer.from(payload, "utf8")).toString("base64"),
      lastModified: ubiTime(0),
      sha256: createHash("sha256").update(payload, "utf8").digest("hex"),
      md5: createHash("md5").update(payload, "utf8").digest("hex"),
    },
  };
}

function connectionBody(connectionId) {
  const iso7 = new Date().toISOString().replace(/\.(\d{3})Z$/u, (_a, x) => `.${x}0000Z`);
  const body = {
    connectionId,
    id: connectionId,
    spaceId: SPACE_ID,
    spaceIds: [SPACE_ID],
    stagingSpaceId: SPACE_ID,
    notificationType: ["US_CONNECTION_ESTABLISHED"],
    notificationTypes: ["US_CONNECTION_ESTABLISHED"],
    ubiLocaleCode: "en-US",
    applicationId: DEFAULT_APP_ID,
    connectionProfileId: "c0d3c0d3-c0d3-c0d3-c0d3-c0d3c0d3c0d3",
    contactUrl: `https://public-ubiservices.ubi.com/v3/profiles/connections/${connectionId}`,
    websocketHost: "wss://127.0.0.1:8443/v1/websocket",
    createdAt: iso7,
    lastModifiedAt: iso7,
  };
  return { status: 200, body };
}

function eventConfigBody() {
  // Event config requires sendPeriodSeconds and a nonempty type set.
  return {
    status: 200,
    body: {
      publicConfig: {
        sendPeriodSeconds: 60,
        playtimeEventPeriodSeconds: 60,
        hmacEnabled: false,
      },
      types: ["player.stats.playtime"],
    },
  };
}

function eventDefinitionsBody() {
  // The native parser requires all three collection fields.
  return {
    status: 200,
    body: {
      attributes: [
        { name: "absolutePlaytime", type: "double", isOptional: true },
        { name: "relativePlaytime", type: "double", isOptional: true },
      ],
      compositions: [{
        name: "player.stats.playtime", type: "standard",
        typeAttributes: [], customAttributes: ["absolutePlaytime", "relativePlaytime"],
      }],
      signals: [],
    },
  };
}

export function matchDynamic(method, url, headers, context = {}) {
  const news = context.newsService?.match(method, url, headers, context.identity);
  if (news) return news;
  const p = url.pathname;
  const appId =
    /\/applications\/([^/]+)\//u.exec(p)?.[1] ??
    String(headers["ubi-appid"] ?? DEFAULT_APP_ID);
  if (context.partyService) {
    const party = context.partyService(method, url, (context.identity ?? identityFromAuth(headers)).userId, context.body);
    if (party) return party;
  }

  if (p === "/v3/profiles/sessions" || p === "/v2/profiles/sessions") {
    if (method === "POST") return sessionBody(headers, appId, true, context.clientIp);
    if (method === "GET") return sessionBody(headers, appId, false, context.clientIp);
    if (method === "DELETE") return { status: 204, body: null };
  }

  if (method === "GET" && /\/applications\/[^/]+\/parameters$/u.test(p)) {
    const groups = (url.searchParams.get("parameterGroups") ?? "")
      .split(",")
      .filter(Boolean);
    return parametersBody(appId, groups);
  }
  if (method === "GET" && /\/spaces\/[^/]+\/parameters$/u.test(p)) {
    return spaceParametersBody(url);
  }
  if (method === "GET" && /\/applications\/[^/]+\/configuration$/u.test(p)) {
    return configurationBody(appId);
  }

  if (method === "GET" && /\/profiles\/[^/]+\/parties$/u.test(p)) {
    return { status: 200, body: { parties: [] } };
  }
  if (method === "GET" && /\/spaces\/[^/]+\/battlepasses\/seasons(?:\/all)?$/u.test(p)) {
    return { status: 200, body: { seasons: [] } };
  }
  if (method === "GET" && /\/profiles\/[^/]+\/battlepasses\/seasons$/u.test(p)) {
    // A missing seasonProgressions array makes the SDK reparse forever and starve later jobs.
    return { status: 200, body: { progressions: [] } };
  }
  if (method === "GET" && /\/spaces\/[^/]+\/configs\/primarystore$/u.test(p)) {
    return { status: 200, body: { mappings: [] } };
  }
  const catalog = /\/spaces\/[^/]+\/(items|offers)\/all$/u.exec(p);
  if (method === "GET" && catalog) {
    return catalogBody(catalog[1]);
  }
  if (method === "GET" && /\/spaces\/[^/]+\/eventsDefinitions$/u.test(p)) {
    return eventDefinitionsBody();
  }
  if (
    method === "GET" &&
    (/\/spaces\/[^/]+\/configs\/events$/u.test(p) || /\/configs\/events$/u.test(p))
  ) {
    return eventConfigBody();
  }
  if (method === "DELETE" && /\/inventory\/expiredDetails$/u.test(p)) {
    return { status: 204, body: null };
  }
  if (method === "GET" && /\/profiles\/[^/]+\/inventory$/u.test(p)) {
    return { status: 200, body: { items: [] } };
  }
  if (method === "GET" && /\/profiles\/[^/]+\/friends$/u.test(p)) {
    return { status: 200, body: { friends: [] } };
  }
  if (method === "GET" && /\/localization\/all$/u.test(p)) {
    // Localization metadata must contain getUrl or the SDK retries until timeout.
    return { status: 200, body: {
      getUrl: "https://127.0.0.1/revival/localization/file",
      getUrlExpiresAt: ubiTime(24 * 60 * 60 * 1000),
      localeCode: headers["ubi-localecode"] ?? "en-US",
      md5: createHash("md5").update(LOCAL_LOCALIZATION_FILE).digest("hex"),
      spaceRevision: 1, revision: 1,
    } };
  }
  if (method === "GET" && p === "/revival/localization/file") {
    return { status: 200, body: LOCAL_LOCALIZATION_FILE,
      headers: { "content-type": "application/octet-stream" } };
  }
  if (method === "GET" && /\/localization$/u.test(p)) {
    return { status: 200, body: { spaceId: SPACE_ID, localizedStrings: [] } };
  }
  if (method === "GET" && /\/profiles\/[^/]+\/privileges$/u.test(p)) {
    // Privilege IDs come from the request; an empty schema grants nothing.
    const ids = url.searchParams.getAll("privilegeIds").flatMap(value => value.split(","))
      .map(value => value.trim()).filter(value => /^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/iu.test(value));
    const lastModifiedAt = ubiTime();
    // The native GUID parser rejects text labels and discards the privilege record.
    const reasonId = "7a0c7a33-51d7-4630-89cf-9fdc4b80c624";
    const displayValues = { name: "Local access", description: "Enabled by the local revival server" };
    const privileges = Object.fromEntries([...new Set(ids)].map(id => [id, {
      computedValue: { isGranted: true, reasonId }, displayValues, lastModifiedAt,
      reasons: [{ reasonId, displayValues, isDefault: true, isGranted: true, lastModifiedAt }],
    }]));
    return { status: 200, body: { privileges } };
  }
  if (method === "GET" && /\/profiles\/entities$/u.test(p)) {
    // FirstBoot requires the collection envelope even when no shared entities exist.
    return { status: 200, body: { entities: [] } };
  }
  if (method === "GET" && /\/news$/u.test(p)) {
    return { status: 200, body: { news: [] } };
  }

  if (method === "GET" && /\/populations?$/u.test(p)) {
    return populationsBody(headers);
  }
  if (method === "PUT" && /\/populations\/data$/u.test(p)) {
    return populationsBody(headers);
  }
  if (method === "GET" && /\/policies$/u.test(p)) {
    return policiesBody();
  }
  if (method === "GET" && /\/(?:profiles|users)$/u.test(p)) {
    return p.endsWith("/users")
      ? userBody(headers, url.searchParams.get("userId"), context.identity)
      : profileBody(headers, url.searchParams.get("profileId"), context.identity);
  }
  const connById = /\/profiles\/connections\/([^/]+)$/u.exec(p);
  if (connById && method === "PATCH") {
    // PATCH acknowledgement must be 204; the SDK misreads a 200 object as an error.
    return { status: 204, body: null };
  }
  if (connById && (method === "GET" || method === "PUT")) {
    return connectionBody(connById[1]);
  }
  if (connById && method === "DELETE") {
    return { status: 200, body: {} };
  }
  if (method === "POST" && /\/profiles\/(?:[^/]+\/)?connections$/u.test(p)) {
    return connectionBody(randomUUID());
  }
  if (method === "GET" && /\/profiles\/(?:[^/]+\/)?connections$/u.test(p)) {
    return { status: 200, body: { connections: [] } };
  }

  const userById = /\/users\/([0-9a-fA-F-]{36})$/u.exec(p);
  if (method === "GET" && userById) {
    return userBody(headers, userById[1], context.identity);
  }
  const profileById = /\/(?:profiles|users)\/([0-9a-fA-F-]{36})$/u.exec(p);
  if (method === "GET" && profileById) {
    return profileBody(headers, profileById[1], context.identity);
  }

  return null;
}
