// UbiServices URL registry and application/space parameter groups.
import ubi from "../ubi.cjs";
import fs from "node:fs";
import path from "node:path";
import buildPolicy from "../build-policy.cjs";

const PLAY_FEATURES = new Map(buildPolicy.BUILDS.map(build => [build.appBuildId,
  JSON.parse(fs.readFileSync(path.join(buildPolicy.DATA_DIRECTORY, "builds", build.name, "matchmaking.json"), "utf8")).features]));

const HTTP_BASE = "https://{env}public-ubiservices.ubi.com/{version}";
// This notification DNS path bypasses the redirect hook; use loopback explicitly.
const WS_URL = "wss://127.0.0.1:8443/v1/websocket";

export const SDK_CLIENT_URLS = {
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
  playerConsentsNextProfile: `${HTTP_BASE}/profiles/{profileId}/consents`,
  // Social actions (and the menus' Ubisoft Connect button) wait for these preferences.
  profilesPlayerPreferencesStandard: `${HTTP_BASE}/profiles/{profileId}/playerPreferences/standard`,
  playerConsentsNextAcceptances: `${HTTP_BASE}/consents/acceptances`,
  profilesGroups: `${HTTP_BASE}/profiles/{profileId}/groups`,
  profilesRichPresences: `${HTTP_BASE}/profiles/{profileId}/richPresences`,
  spacesRichPresences: `${HTTP_BASE}/spaces/{spaceId}/richPresences`,
  profilesParties: `${HTTP_BASE}/profiles/{profileId}/parties`,
  spacesParties: `${HTTP_BASE}/spaces/{spaceId}/parties`,
  spacesPartiesPartyIdMembersProfileId: `${HTTP_BASE}/spaces/{spaceId}/parties/{partyId}/members/{profileId}`,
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

// Startup requires notification connection info. Keep population updates on HTTP.
const FEATURE_SWITCHES = {
  populationsAutomaticUpdate: false,
  notificationRequestConnections: true,
  notificationWebsocket: true,
  webSocketClient: true,
};

// The SDK subscribes to the types set to true here and drops every other pushed notification.
const NOTIFICATION_TYPES = Object.fromEntries([
  "FRIENDS_STATUS_CHANGED",
  "PARTY_MEMBER_ADDED", "PARTY_MEMBER_REMOVED", "PARTY_MEMBER_UPDATED", "PARTY_PARTY_OWNER_UPDATED", "PARTY_PARTY_UPDATED",
  "PARTY_PARTY_LOCKSTATE_UPDATED",
  "PARTY_INVITATION_SENT", "PARTY_INVITATION_ACCEPTED", "PARTY_INVITATION_DECLINED",
  "PARTY_INVITATION_CANCELLED", "PARTY_INVITATION_EXPIRED",
].map((type) => [type, true]));

const APPLICATION_GROUPS = {
  // An empty Battlecat space ID prevents environment resolution.
  "us-staging": { spaceId: ubi.SPACE_ID },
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
  "us-sdkClientFeaturesSwitches": FEATURE_SWITCHES,
  "us-sdkClientLogin": {
    populationHttpRequestOptimizationEnabled: true,
    populationHttpRequestOptimizationRetryCount: 0,
    populationHttpRequestOptimizationRetryTimeoutIntervalMsec: 5000,
    populationHttpRequestOptimizationRetryTimeoutIncrementMsec: 1000,
  },
  "us-sdkClientUrls": SDK_CLIENT_URLS,
  "battlecat-serverMaintenanceStatus": { IsServerUnderMaintenance: false },
  "battlecat-serverEnvironmentSettings": {
    // Environment selection requires either a region or an explicit proxy address.
    ServerRegion: "",
    ProxylistServerAddress: "127.0.0.1:11001",
    PublicKeyStoreAddress: "127.0.0.1:11000",
    // The launcher's selected server owns these addresses, including patched clients with local overrides.
    OverrideServerEnvironmentCommandLineArgsIfPresent: true,
  },
  "battlecat-microServiceKillSwitches": { Social: false, Money: false, Gifting: false, Clans: false },
};

const SPACE_GROUPS = {
  "us-sdkClientNotificationsInternal": NOTIFICATION_TYPES,
  "us-sdkClientFeaturesSwitches": FEATURE_SWITCHES,
  "us-GlobalSpaceConfig": { friendsSpaceId: ubi.SPACE_ID, spaceId: ubi.SPACE_ID },
  // A missing playCasual switch disables casual playlists; debug and lock switches stay absent.
  "battlecat-baseFeatureSwitches": Object.fromEntries([
    "playCasual", "playShootingGallery", "playCustomMatch", "playHighlightedMode",
    "profile", "loadoutsTab", "factionTab", "challengesProfileTab", "progressionProfileTab",
    "partyManagement", "quickParty", "followSystem", "textChat", "quickChat", "pingSystem",
    "killcamReplay", "killCounter", "careerStats", "careerStatsV2", "characterSkins", "weaponSkins",
    "weaponChallenges", "dailyChallenges", "badgeChallenges", "medalChallenges", "factionMastery", "factionLoadoutSelectV2",
    "detailedFactionFlow", "endOfMatchProgression", "postMatchProgressParade", "teamChange",
    "dynamicSpawnHeading", "mantleV0", "oneShotKillsV2", "pistolSprintV2", "firebombv2", "spiderbotv2",
    "pickUpsUltra", "customizablePlayerCard", "customizableEmojis", "customizableMVPAnimations",
    "weaponMasteryV2", "weaponMasteryChallenges", "weaponMasteryUIParade", "weaponReticleCustomization",
    "prestigeSystem", "privateCustomLoadouts", "customLoadoutRules", "playScreenWithNewModeShortcut",
    "gameServerLobby", "gameServerLobbyLooping",
    // Without these the client lets players use every store item; with them the inventory
    // (ubiservices/store.js, server.ini [Unlocks]) decides. S2 has no _Cosmetics switch.
    // attachmentLock gates weapon attachments behind each weapon's AttachmentLevelRequirement.
    "attachmentLock",
    "validateStoreItemOwnership", "validateStoreItemOwnership_Cosmetics", "validateStoreItemOwnership_WeaponsAndAttachments",
  ].map((name) => [name, true])),
  "us-sdkClientUrls": SDK_CLIENT_URLS,
  "battlecat-keelSettings": {
    // Verification requires a CA entity we do not serve; false selects the native bypass.
    ShouldVerifyGameServerServerCertificate: false,
    // Disable the bootstrap watchdog while the post-join runtime is incomplete.
    "keel.disable_timeout": true,
  },
};

function parameters(known, groups) {
  return { parameters: Object.fromEntries(groups.map((group) =>
    [group, { fields: { ...(known[group] ?? {}) }, relatedPopulation: null }])) };
}

/// Every requested group is returned, with empty fields when unknown; no groups selects all.
export function applicationParameters(groups) {
  return parameters(APPLICATION_GROUPS, groups.length ? groups : Object.keys(APPLICATION_GROUPS));
}

/// Every requested group is returned, with empty fields when unknown.
export function spaceParameters(groups, appBuildId, { attachmentsUnlocked = false } = {}) {
  const result = parameters(SPACE_GROUPS, groups);
  const fields = result.parameters["battlecat-baseFeatureSwitches"]?.fields;
  const features = PLAY_FEATURES.get(appBuildId);
  if (fields && features) {
    for (const name of ["playCasual", "playShootingGallery", "playCustomMatch", "playHighlightedMode", "playPvE", "playScreenWithNewModeShortcut"])
      delete fields[name];
    for (const name of features) fields[name] = true;
  }
  if (fields && attachmentsUnlocked) fields.attachmentLock = false;
  return result;
}
