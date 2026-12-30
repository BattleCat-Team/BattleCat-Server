// Replay captured S2/S3 requests. Update the golden file only for intentional API changes.
import assert from "node:assert/strict";
import { createHash, randomUUID } from "node:crypto";
import fs from "node:fs";
import { request } from "node:http";
import os from "node:os";
import path from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { createAuthService } from "../src/auth/service.js";
import { publicEndpoints } from "../src/endpoints.js";
import { createLogger } from "../src/logger.js";
import { close, createBackendServer, listen } from "../src/server.js";

const GOLDEN = new URL("./golden/client-replay.json", import.meta.url);
const APP_ID = "66333333-e688-4d1f-b693-39267e890df2";
const SPACE_ID = "30101a43-422c-4c6b-ab19-e6ea319a5dfa";
const PARTY_ID = "11111111-1111-1111-1111-111111111111";
const STABLE_UUIDS = new Set([APP_ID, SPACE_ID, PARTY_ID, "c0d3c0d3-c0d3-c0d3-c0d3-c0d3c0d3c0d3",
  "c0d3c0d3-c0d3-c0d3-c0d3-000000000001", "7a0c7a33-51d7-4630-89cf-9fdc4b80c624"]);
const APPLICATION_GROUPS = "us-staging,us-sdkClientUrlsPlaceholders,us-sdkClientHttpConfig,us-sdkClientAegirSettings," +
  "us-sdkClientClub,us-sdkClientFeaturesSwitches,us-sdkClientLogin,us-sdkClientUrls,us-sdkClientChina,us-sdkClientUplay," +
  "us-sdkClientFleet,us-sdkClientGlobalAppConfig,us-sdkClientRemoteGaming,us-sdkClientTelemetry," +
  "battlecat-serverEnvironmentSettings,battlecat-serverMaintenanceStatus";
const SPACE_GROUPS = "us-sdkClientFeaturesSwitches,us-GlobalSpaceConfig,us-sdkClientRemoteLogsGame,us-sdkClientSettings," +
  "us-sdkClientSettingsHttpGame,us-sdkClientSettingsHttpInternal,us-sdkClientUrls,us-sdkClientMocks,us-simulation," +
  "us-sdkClientSettingsCacheTTL,us-sdkClientRemoteLogsInternal,us-sdkClientNotificationsGame," +
  "us-sdkClientNotificationsInternal,us-sdkClientNotificationsSpaceIds,us-override," +
  "us-sdkClientSettingsSecondaryStoreSync,us-sdkClientStorm,us-sdkClientSettingsWebSocketGame," +
  "us-sdkClientSettingsWebSocketInternal,us-sdkClientFeaturesSwitches,battlecat-baseFeatureSwitches," +
  "battlecat-customSettings,battlecat-liveEventSettings,UbiConnect,battlecat-clientTelemetry,battlecat-keelSettings," +
  "battlecat-serverEnvironmentSettings,battlecat-microServiceKillSwitches";

function send(port, method, target, { headers = {}, body } = {}) {
  const payload = body === undefined ? undefined : Buffer.from(typeof body === "string" ? body : JSON.stringify(body));
  return new Promise((resolve, reject) => {
    const req = request({ host: "127.0.0.1", port, method, path: target, headers: {
      ...(payload ? { "content-type": "application/json", "content-length": payload.length } : {}), ...headers,
    } }, (response) => {
      const chunks = [];
      response.on("data", (chunk) => chunks.push(chunk));
      response.on("end", () => resolve({ status: response.statusCode, headers: response.headers, body: Buffer.concat(chunks) }));
    });
    req.on("error", reject);
    req.end(payload);
  });
}

/// Masks per-run values; every other byte of the response is compared.
function normalize(value, key = "") {
  if (typeof value === "string") {
    if (/^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/iu.test(value)) return STABLE_UUIDS.has(value) ? value : "<uuid>";
    if (/\/revival\/items\/[0-9a-f]{8}\//u.test(value)) return value.replace(/items\/[0-9a-f]{8}/u, "items/<hash>");
    if (/^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?Z$/u.test(value)) return "<time>";
    if (key === "version") return "<version>";
    if (/^[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+$/u.test(value)) return "<ticket>";
    if (["accessToken", "sessionKey"].includes(key)) return "<token>";
    // The catalog payload is checked by its sha256 and md5 (test/store.test.js covers its items).
    if (["compressedItems", "compressedOffers"].includes(key)) return "<gzip>";
    let text = value;
    for (const [pattern, replacement] of [[/[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}/giu, (uuid) => STABLE_UUIDS.has(uuid) ? uuid : "<uuid>"]])
      text = text.replace(pattern, replacement);
    return text;
  }
  if (Array.isArray(value)) return value.map((item) => normalize(item, key));
  // Changes with every quest (test/quest-files.test.js covers the files).
  if (key === "questFiles") return { ...value, sha256: "<sha256>" };
  if (value && typeof value === "object")
    return Object.fromEntries(Object.entries(value).map(([name, item]) => [name, normalize(item, name)]));
  return value;
}

function describe(response) {
  const type = response.headers["content-type"] ?? null;
  let body;
  if (type?.startsWith("application/json")) body = normalize(JSON.parse(response.body.toString("utf8")));
  else body = { bytes: response.body.length, sha256: createHash("sha256").update(response.body).digest("hex") };
  return { status: response.status, type, body };
}

async function replay(port, build) {
  const transcript = [];
  const record = async (label, method, target, options) => {
    const response = await send(port, method, target, options);
    transcript.push({ request: `${method} ${normalize(target)}`, label, ...describe(response) });
    return response;
  };
  const json = (response) => JSON.parse(response.body.toString("utf8"));

  // Launcher (client/launcher/src/backend.cpp).
  await record("discovery", "GET", "/revival/v1/server");
  const connected = json(await record("connect", "POST", "/revival/v1/auth/connect", { body: { username: "ReplayTester" } }));
  const bearer = { authorization: `Bearer ${connected.accessToken}` };
  await record("session", "GET", "/revival/v1/auth/session", { headers: bearer });
  const bootstrap = json(await record("bootstrap", "POST", "/revival/v1/auth/bootstrap-ticket", { headers: bearer, body: {} }));

  // The game's UbiServices SDK.
  const sdk = { "ubi-appid": APP_ID, "ubi-appbuildid": build, "ubi-localecode": "en-US", "ubi-populations": "US_EMPTY_VALUE" };
  const session = json(await record("game session", "POST", "/v3/profiles/sessions", {
    headers: { ...sdk, authorization: `Ubi_v1 t=${bootstrap.ticket}` }, body: {},
  }));
  const user = session.userId;
  const headers = { ...sdk, authorization: `Ubi_v1 t=${session.ticket}`, "ubi-sessionid": session.sessionId };
  const call = (label, method, target, body) => record(label, method, target, { headers, body });
  await call("application parameters", "GET", `/v2/applications/${APP_ID}/parameters?parameterGroups=${APPLICATION_GROUPS}`);
  await call("population", "PUT", "/v1/profiles/me/populations/data", { spaceId: SPACE_ID,
    data: { ubiservices_population_id: `${build.split("_")[0]}_live`, US_SDK_APPLICATION_BUILD_ID: build } });
  await call("populations", "GET", "/v1/profiles/me/populations");
  await call("space parameters", "GET", `/v2/spaces/${SPACE_ID}/parameters?parameterGroups=${SPACE_GROUPS}`);
  await call("privileges", "GET", `/v2/profiles/${user}/privileges?spaceId=${SPACE_ID}&privilegeIds=${SPACE_ID}`);
  await call("primary store", "GET", `/v1/spaces/${SPACE_ID}/configs/primarystore`);
  await call("event definitions", "GET", `/v1/spaces/${SPACE_ID}/eventsDefinitions`);
  await call("event config", "GET", `/v4/spaces/${SPACE_ID}/configs/events`);
  await call("global event config", "GET", "/v4/configs/events");
  await call("notification connection", "PATCH", `/v3/profiles/connections/${randomUUID()}`,
    { notificationType: [], obj: {}, ubiLocaleCode: "en-US" });
  await call("items", "GET", `/v1/spaces/${SPACE_ID}/items/all`);
  await call("offers", "GET", `/v1/spaces/${SPACE_ID}/offers/all`);
  await call("expired inventory", "DELETE",
    `/v1/profiles/${user}/inventory/expiredDetails?spaceId=${SPACE_ID}&expiredBefore=2026-10-12T20:13:28Z`);
  await call("user", "GET", `/v3/users/${user}?fields=country,preferredLanguage`);
  await call("friends", "GET", `/v3/profiles/${user}/friends?spaceId=${SPACE_ID}`);
  const localization = json(await call("localization", "GET", "/v1/localization/all?tag=Battlecat"));
  await call("localization file", "GET", new URL(localization.getUrl).pathname);
  await call("news", "GET", `/v1/news?spaceId=${SPACE_ID}`);
  await call("inventory", "GET", `/v1/profiles/${user}/inventory?spaceId=${SPACE_ID}`);
  await call("entities", "GET", `/v2/profiles/entities?spaceId=${SPACE_ID}&offset=0&limit=10`);
  await call("entity save", "POST", "/v2/profiles/entities",
    { profileId: user, spaceId: SPACE_ID, type: "GeneralProfileSave", name: "GeneralProfileSave", tags: [], obj: {} });
  await call("battle pass seasons", "GET", `/v2/spaces/${SPACE_ID}/battlepasses/seasons?orderBy=visibilityStartsAt&tags=&tierDetails=true`);
  await call("battle pass progress", "GET", `/v2/profiles/${user}/battlepasses/seasons?spaceId=${SPACE_ID}`);
  const party = { ownerProfileId: user, obj: { ownerPlatformId: "Uplay:c0d3c0d3-c0d3-c0d3-c0d3-000000000001" } };
  const created = json(await call("party", "POST", `/v1/spaces/${SPACE_ID}/parties`, party));
  await call("party again", "POST", `/v1/spaces/${SPACE_ID}/parties`, party);
  await call("parties", "GET", `/v1/profiles/${user}/parties?limit=20&offset=0&spaceId=${SPACE_ID}`);
  await call("party token", "POST", `/v1/spaces/${SPACE_ID}/parties/${created.partyId}/accessTokens`);
  await call("party auto-remove", "PUT", `/v1/profiles/${user}/parties/${created.partyId}/autoRemoveOnDisconnect`,
    { spaceId: SPACE_ID, applicationIds: [APP_ID] });
  await call("leave party", "DELETE", `/v1/spaces/${SPACE_ID}/parties/${created.partyId}/members/${user}`);
  await call("unknown endpoint", "GET", "/v1/not/a/real/endpoint");
  await record("avatar", "GET", `/${user}/default_146_146.png`, { headers: { host: "avatars.ubisoft.com:443" } });
  await record("news image", "GET", "/revival/news/media/news-background.png", { headers: { host: "127.0.0.1" } });
  return transcript;
}

test("both client builds receive the recorded UbiServices contract", { timeout: 60_000 }, async (t) => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "xdr-client-replay-"));
  const previousParty = process.env.XD_LOCAL_PARTY_ID;
  process.env.XD_LOCAL_PARTY_ID = PARTY_ID;
  const newsFile = path.join(root, "news.json");
  fs.writeFileSync(newsFile, JSON.stringify({ news: [{ id: "1", title: "Replay news", body: "Fixed text.", placements: ["Main menu"],
    image: "news-background.png", publishedAt: "2020-01-01T00:00:00Z", expiresAt: "2099-01-01T00:00:00Z" }] }));
  const rewardsTrackFile = path.join(root, "rewards-track.json");
  fs.writeFileSync(rewardsTrackFile, JSON.stringify({ tracks: [{ id: "replay", name: "Replay track", xpPerTier: 100,
    tiers: [{ rewards: [{ item: "EE774F4B624ED8240002BC6579595E67" }] }, { rewards: [{ item: "41923D23FF2FF84EF001EC208D607E8D", quantity: 2 }] }] }] }));
  const config = {
    host: "127.0.0.1", port: 0, useTls: false, maxBodyBytes: 1_048_576, discoveryMode: true, discoveryStatus: 200,
    responseLatencyMs: 0, diagnosticSessionDelayMs: 0, logRequestBodies: false, logResponseBodies: false,
    serverName: "BattleCat", publicBackendUrl: "", newsFile, rewardsTrackFile, unlocks: [],
    newsAssetsDirectory: fileURLToPath(new URL("../assets/news/", import.meta.url)),
    endpoints: publicEndpoints({ publicBackendUrl: "", wsPort: 8443, publicAddress: "127.0.0.1", proxyListPort: 11001, keyStorePort: 11000 }),
  };
  const auth = createAuthService({ directory: path.join(root, "data"), mode: "open" });
  const logger = createLogger({ consoleOutput: false });
  const server = createBackendServer({ config, routes: new Map(), logger, auth });
  t.after(async () => {
    await close(server);
    await auth.close();
    await logger.close();
    if (previousParty === undefined) delete process.env.XD_LOCAL_PARTY_ID;
    else process.env.XD_LOCAL_PARTY_ID = previousParty;
    fs.rmSync(root, { recursive: true, force: true, maxRetries: 10, retryDelay: 50 });
  });
  const { port } = await listen(server, config);
  const transcript = { main_1963: await replay(port, "main_1963"), s02_65: await replay(port, "s02_65") };
  if (process.env.XD_UPDATE_GOLDEN) {
    fs.mkdirSync(new URL("./golden/", import.meta.url), { recursive: true });
    fs.writeFileSync(GOLDEN, JSON.stringify(transcript, null, 2) + "\n");
  }
  const expected = JSON.parse(fs.readFileSync(GOLDEN, "utf8"));
  for (const build of Object.keys(expected))
    for (const [index, entry] of expected[build].entries())
      assert.deepEqual(transcript[build][index], entry, `${build} #${index} ${entry.label}`);
  assert.deepEqual(transcript, expected);
});
