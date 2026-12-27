import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { gunzipSync } from "node:zlib";
import { request as httpRequest } from "node:http";
import { after, before, test } from "node:test";
import { createAuthService } from "../src/auth/service.js";
import { createLogger, redactHeaders } from "../src/logger.js";
import { close, createBackendServer, listen } from "../src/server.js";

const logger = createLogger({ consoleOutput: false });
const config = {
  host: "127.0.0.1",
  port: 0,
  useTls: false,
  maxBodyBytes: 64,
  logRequestBodies: false,
  discoveryMode: true,
  discoveryStatus: 200,
  unlocks: [],
};
const directory = fs.mkdtempSync(path.join(os.tmpdir(), "revival-server-test-"));
const auth = createAuthService({ directory, mode: "open" });
const server = createBackendServer({ config, logger, auth });
const login = auth.connect("ServerTest", "127.0.0.1");
/// The launcher's bootstrap ticket, which the game presents when it creates its session.
const bootstrap = () => auth.issueBootstrapTicket(login.accessToken).ticket;
const game = auth.gameSession(bootstrap(), "s02_65", true);
const signedIn = { authorization: `Ubi_v1 t=${game.ticket}` };
let baseUrl;

before(async () => {
  const address = await listen(server, config);
  baseUrl = `http://127.0.0.1:${address.port}`;
});

after(async () => {
  await close(server);
  await auth.close();
  await logger.close();
  fs.rmSync(directory, { recursive: true, force: true });
});

test("health endpoint reports readiness", async () => {
  const response = await fetch(`${baseUrl}/healthz`);
  const body = await response.json();
  assert.equal(response.status, 200);
  assert.equal(body.status, "ok");
  assert.equal(body.service, "battlecat-backend");
  assert.ok(response.headers.get("x-request-id"));
});

test("discovery mode accepts and answers unknown routes", async () => {
  const response = await fetch(`${baseUrl}/some/unmapped/probe`, {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ probe: true }),
  });
  assert.equal(response.status, 200);
  assert.deepEqual(await response.json(), {});
});

test("post-login responses contain the native SDK's required collections", async () => {
  for (const [path, field] of [
    ["/v2/spaces/local-space/battlepasses/seasons?orderBy=visibilityStartsAt&tierDetails=true", "seasons"],
    ["/v2/spaces/local-space/battlepasses/seasons/all", "seasons"],
    ["/v2/profiles/local-profile/battlepasses/seasons?spaceId=local-space", "progressions"],
    ["/v1/profiles/local-profile/parties?limit=20&offset=0&spaceId=local-space", "parties"],
    ["/v2/profiles/entities?spaceId=local-space&offset=0&limit=10", "entities"],
  ]) {
    const response = await fetch(`${baseUrl}${path}`, { headers: signedIn });
    assert.equal(response.status, 200);
    assert.deepEqual(await response.json(), { [field]: [] });
  }
});

test("party creation reads the client object from the HTTP request body", async () => {
  const space = "30101a43-422c-4c6b-ab19-e6ea319a5dfa";
  const response = await fetch(`${baseUrl}/v1/spaces/${space}/parties`, {
    method: "POST", headers: { "content-type": "application/json", ...signedIn },
    body: JSON.stringify({ obj: { mode: "local" } }),
  });
  assert.equal(response.status, 200);
  const party = await response.json();
  assert.deepEqual(party.obj, { mode: "local" });
  assert.equal(party.ownerProfileId, login.user.id);
  const deleted = await fetch(`${baseUrl}/v1/parties/${party.partyId}`, { method: "DELETE", headers: signedIn });
  assert.equal(deleted.status, 204);
});

test("player endpoints require the game's session ticket", async () => {
  for (const [method, path] of [["GET", `/v3/users/${login.user.id}`], ["GET", `/v1/profiles/${login.user.id}/parties`]]) {
    assert.equal((await fetch(`${baseUrl}${path}`, { method })).status, 401);
    assert.equal((await fetch(`${baseUrl}${path}`, { method, headers: { authorization: "Ubi_v1 t=forged.ticket.value" } })).status, 401);
  }
  const user = await (await fetch(`${baseUrl}/v3/users/${login.user.id}`, { headers: signedIn })).json();
  assert.equal(user.nameOnPlatform, "ServerTest");
});

test("PlayerPrivilegesNext has a usable URL in application and space config", async () => {
  for (const scope of ["applications/local-app", "spaces/local-space"]) {
    const response = await fetch(`${baseUrl}/v2/${scope}/parameters?parameterGroups=us-sdkClientUrls`);
    const { parameters } = await response.json();
    assert.equal(parameters["us-sdkClientUrls"].fields.playerPrivilegesProfile,
      "https://{env}public-ubiservices.ubi.com/{version}/profiles/{profileId}/privileges");
  }
  const response = await fetch(`${baseUrl}/v1/profiles/local-profile/privileges?privilegeIds=local-privilege`);
  assert.equal(response.status, 200);
  assert.deepEqual(await response.json(), { privileges: {} });
});

test("local privileges grant exactly the requested UUIDs with the native nested schema", async () => {
  const first = "30101a43-422c-4c6b-ab19-e6ea319a5dfa";
  const second = "025dfaed-82ea-4f0b-acc0-68485f850fad";
  for (const version of ["v1", "v2"]) {
    const response = await fetch(`${baseUrl}/${version}/profiles/local-profile/privileges?privilegeIds=${first},${second},${first}&privilegeIds=__proto__`);
    assert.equal(response.status, 200);
    const { privileges } = await response.json();
    assert.deepEqual(Object.keys(privileges), [first, second]);
    for (const privilege of Object.values(privileges)) {
      assert.equal(privilege.computedValue.isGranted, true);
      assert.match(privilege.computedValue.reasonId,
        /^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/iu);
      assert.notEqual(privilege.computedValue.reasonId, "00000000-0000-0000-0000-000000000000");
      assert.equal(typeof privilege.displayValues.name, "string");
      assert.equal(typeof privilege.displayValues.description, "string");
      assert.match(privilege.lastModifiedAt, /^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d{7}Z$/u);
      assert.deepEqual(privilege.reasons, []);
    }
  }
});

test("the SDK can read the local communication setting for its signed-in profile", async () => {
  const scope = `${baseUrl}/v2/spaces/local-space/parameters?parameterGroups=us-sdkClientUrls`;
  const { parameters } = await (await fetch(scope)).json();
  assert.equal(parameters["us-sdkClientUrls"].fields.playerConsentsNextProfile,
    "https://{env}public-ubiservices.ubi.com/{version}/profiles/{profileId}/consents");

  const communication = "8212886d-abfa-49fb-b95f-169122881030";
  const other = "244fefdf-9ea5-4399-b632-5ba9edacd810";
  const url = `${baseUrl}/v2/profiles/${game.user.id}/consents?consentIds=${other},${communication}`;
  const response = await fetch(url, { headers: signedIn });
  assert.equal(response.status, 200);
  const { consents } = await response.json();
  assert.deepEqual(Object.keys(consents), [communication]);
  assert.equal(consents[communication].consentValue, "public");
  const display = consents[communication].displayValues;
  for (const entry of [display, display.consentValue]) {
    assert.equal(typeof entry.name, "string");
    assert.equal(typeof entry.description, "string");
  }
  assert.equal((await fetch(url)).status, 401);
  assert.equal((await fetch(url.replace(game.user.id, other), { headers: signedIn })).status, 403);
});

test("social actions can load the standard player preferences of the signed-in profile", async () => {
  const scope = `${baseUrl}/v2/spaces/local-space/parameters?parameterGroups=us-sdkClientUrls`;
  const { parameters } = await (await fetch(scope)).json();
  assert.equal(parameters["us-sdkClientUrls"].fields.profilesPlayerPreferencesStandard,
    "https://{env}public-ubiservices.ubi.com/{version}/profiles/{profileId}/playerPreferences/standard");

  const url = `${baseUrl}/v1/profiles/${game.user.id}/playerPreferences/standard?spaceId=local-space`;
  const response = await fetch(url, { headers: signedIn });
  assert.equal(response.status, 200);
  const preferences = await response.json();
  assert.equal(preferences.crossPlayEnabled, true);
  assert.match(preferences.lastModifiedAt, /^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d{7}Z$/u);
  assert.equal((await fetch(url)).status, 401);
  const other = "244fefdf-9ea5-4399-b632-5ba9edacd810";
  assert.equal((await fetch(url.replace(game.user.id, other), { headers: signedIn })).status, 403);
});

test("the game can save the standard player preferences of the signed-in profile", async () => {
  const url = `${baseUrl}/v1/profiles/${game.user.id}/playerPreferences/standard?spaceId=local-space`;
  const save = (target, headers) => fetch(target, {
    method: "PATCH", headers: { ...headers, "content-type": "application/json" }, body: '{"crossPlayEnabled":true}',
  });
  const response = await save(url, signedIn);
  assert.equal(response.status, 200);
  const preferences = await response.json();
  assert.equal(preferences.crossPlayEnabled, true);
  assert.match(preferences.lastModifiedAt, /^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d{7}Z$/u);
  assert.equal((await save(url)).status, 401);
  const other = "244fefdf-9ea5-4399-b632-5ba9edacd810";
  assert.equal((await save(url.replace(game.user.id, other), signedIn)).status, 403);
});

test("chat recipients can resolve communication consent for the sender's local profile", async () => {
  const scope = `${baseUrl}/v2/spaces/local-space/parameters?parameterGroups=us-sdkClientUrls`;
  const { parameters } = await (await fetch(scope)).json();
  assert.equal(parameters["us-sdkClientUrls"].fields.playerConsentsNextAcceptances,
    "https://{env}public-ubiservices.ubi.com/{version}/consents/acceptances");

  const sender = auth.connect("ChatSender", "127.0.0.1").user.id;
  const unknown = "00000000-0000-4000-8000-000000000001";
  const communication = "8212886d-abfa-49fb-b95f-169122881030";
  const url = `${baseUrl}/v2/consents/acceptances?consentIds=${communication}&targetProfileIds=${sender},${unknown}`;
  const response = await fetch(url, { headers: signedIn });
  assert.equal(response.status, 200);
  assert.deepEqual(await response.json(), { acceptances: {
    [communication]: { targetProfiles: { [sender]: { consented: true }, [unknown]: { consented: false } } },
  } });
  assert.equal((await fetch(url)).status, 401);
  assert.equal((await fetch(url.replace(sender, "bad-profile"), { headers: signedIn })).status, 400);
});

test("localization metadata identifies a downloadable file with matching digest", async () => {
  const response = await fetch(`${baseUrl}/v1/localization/all?tag=Battlecat`, {
    headers: { "ubi-localecode": "de-DE" },
  });
  const metadata = await response.json();
  assert.equal(new URL(metadata.getUrl).origin, "https://127.0.0.1");
  assert.equal(metadata.localeCode, "de-DE");
  assert.ok(Date.parse(metadata.getUrlExpiresAt) > Date.now());
  assert.equal(metadata.spaceRevision, 1);
  assert.equal(metadata.revision, 1);
  const file = await fetch(`${baseUrl}${new URL(metadata.getUrl).pathname}`);
  const payload = Buffer.from(await file.arrayBuffer());
  assert.equal(file.status, 200);
  assert.equal(file.headers.get("content-encoding"), null);
  assert.equal(file.headers.get("content-type"), "application/octet-stream");
  assert.equal(createHash("md5").update(payload).digest("hex"), metadata.md5);
  assert.deepEqual(JSON.parse(gunzipSync(payload).toString("utf8")), {
    spaceId: "30101a43-422c-4c6b-ab19-e6ea319a5dfa", localizedStrings: [],
  });
});

test("session login returns a ubiservices session object", async () => {
  const response = await fetch(`${baseUrl}/v3/profiles/sessions`, {
    method: "POST",
    headers: { "content-type": "application/json", authorization: `Ubi_v1 t=${bootstrap()}`, "ubi-appbuildid": "s02_65" },
    body: JSON.stringify({}),
  });
  assert.equal(response.status, 200);
  assert.equal(response.headers.get("content-type"), "application/json; charset=utf-8");
  assert.equal(response.headers.get("ubi-forwarded-by"), "ue1-p-us-public-nginx-local");
  assert.match(response.headers.get("ubi-transactionid"), /^[0-9a-f-]{36}$/u);
  assert.ok(response.headers.get("ubi-sessionid"));
  const body = await response.json();
  assert.equal(body.platformType, "uplay");
  assert.equal(body.spaceId, "30101a43-422c-4c6b-ab19-e6ea319a5dfa");
  assert.equal(body.ticket.split(".").length, 3);
  assert.ok(body.sessionId && body.profileId && body.userId);
  assert.notEqual(body.sessionId, body.userId);
  assert.equal(response.headers.get("ubi-sessionid"), body.sessionId);
  assert.match(body.expiration, /\.\d{7}Z$/u);
});

test("session ticket carries the client build for the game-server choice", async () => {
  const session = (headers) => fetch(`${baseUrl}/v3/profiles/sessions`, {
    method: "POST",
    headers: { "content-type": "application/json", authorization: `Ubi_v1 t=${bootstrap()}`, ...headers },
    body: JSON.stringify({}),
  });
  const claims = async (headers) => {
    const { ticket } = await (await session(headers)).json();
    return JSON.parse(Buffer.from(ticket.split(".")[1], "base64url").toString("utf8"));
  };
  assert.equal((await claims({ "ubi-appbuildid": "s02_65" })).appBuildId, "s02_65");
  assert.equal((await claims({ "ubi-appbuildid": "main_1963" })).appBuildId, "main_1963");
  assert.equal((await session({})).status, 400, "the build decides the game server");
  assert.equal((await session({ "ubi-appbuildid": "bad build/id" })).status, 400);
});

test("session login drains its request body before replying", { timeout: 3000 }, async () => {
  const { status, body } = await new Promise((resolve, reject) => {
    const request = httpRequest(`${baseUrl}/v3/profiles/sessions`, {
      method: "POST",
      headers: { "content-length": "2", authorization: `Ubi_v1 t=${bootstrap()}`, "ubi-appbuildid": "s02_65" },
    }, (response) => {
      const chunks = [];
      response.on("data", (chunk) => chunks.push(chunk));
      response.on("end", () => resolve({
        status: response.statusCode,
        body: JSON.parse(Buffer.concat(chunks).toString("utf8")),
      }));
    });
    request.on("error", reject);
    request.end("{}");
  });
  assert.equal(status, 200);
  assert.equal(body.platformType, "uplay");
});

test("application parameters report maintenance off", async () => {
  const response = await fetch(
    `${baseUrl}/v2/applications/66333333-e688-4d1f-b693-39267e890df2/parameters` +
      `?parameterGroups=battlecat-serverMaintenanceStatus,unknown-group`,
  );
  assert.equal(response.status, 200);
  const body = await response.json();
  assert.deepEqual(body, {
    parameters: {
      "battlecat-serverMaintenanceStatus": {
        fields: { IsServerUnderMaintenance: false },
        relatedPopulation: null,
      },
      "unknown-group": { fields: {}, relatedPopulation: null },
    },
  });
});

test("game environment supplies the native proxy address contract", async () => {
  const response = await fetch(
    `${baseUrl}/v2/applications/66333333-e688-4d1f-b693-39267e890df2/parameters` +
      `?parameterGroups=battlecat-serverEnvironmentSettings`,
  );
  assert.equal(response.status, 200);
  const { parameters } = await response.json();
  const fields = parameters["battlecat-serverEnvironmentSettings"].fields;
  for (const key of ["ServerRegion", "ProxylistServerAddress", "PublicKeyStoreAddress"]) {
    assert.equal(typeof fields[key], "string");
  }
  const parts = fields.ProxylistServerAddress.split(":");
  assert.equal(parts.length, 2);
  assert.equal(parts[0], "127.0.0.1");
  assert.ok(Number(parts[1]) > 0 && Number(parts[1]) <= 65535);
  assert.equal(typeof fields.OverrideServerEnvironmentCommandLineArgsIfPresent, "boolean");
});

test("keel settings disable game-server certificate verification", async () => {
  const response = await fetch(
    `${baseUrl}/v2/spaces/30101a43-422c-4c6b-ab19-e6ea319a5dfa/parameters` +
      `?parameterGroups=battlecat-keelSettings`,
  );
  assert.equal(response.status, 200);
  const { parameters } = await response.json();
  assert.equal(parameters["battlecat-keelSettings"].fields.ShouldVerifyGameServerServerCertificate, false);
});

test("space parameters use the same response structure", async () => {
  const response = await fetch(
    `${baseUrl}/v1/spaces/30101a43-422c-4c6b-ab19-e6ea319a5dfa/parameters`,
  );
  assert.equal(response.status, 200);
  assert.deepEqual(await response.json(), { parameters: {} });
});

test("requested SDK login settings retain typed values", async () => {
  const response = await fetch(
    `${baseUrl}/v2/applications/66333333-e688-4d1f-b693-39267e890df2/parameters` +
      `?parameterGroups=us-sdkClientLogin,us-sdkClientFeaturesSwitches`,
  );
  assert.equal(response.status, 200);
  const { parameters } = await response.json();
  assert.equal(
    parameters["us-sdkClientLogin"].fields.populationHttpRequestOptimizationEnabled,
    true,
  );
  assert.equal(
    parameters["us-sdkClientLogin"].fields.populationHttpRequestOptimizationRetryCount,
    0,
  );
  assert.equal(
    parameters["us-sdkClientFeaturesSwitches"].fields.populationsAutomaticUpdate,
    false,
  );
});

test("staging parameters identify the Battlecat space", async () => {
  const response = await fetch(
    `${baseUrl}/v2/applications/66333333-e688-4d1f-b693-39267e890df2/parameters` +
      `?parameterGroups=us-staging`,
  );
  assert.equal(response.status, 200);
  const { parameters } = await response.json();
  assert.equal(
    parameters["us-staging"].fields.spaceId,
    "30101a43-422c-4c6b-ab19-e6ea319a5dfa",
  );
});

test("population update returns an empty list like the real UbiServices server", async () => {
  const response = await fetch(`${baseUrl}/v1/profiles/me/populations/data`, {
    method: "PUT",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({}),
  });
  assert.equal(response.status, 200);
  const body = await response.json();
  assert.deepEqual(body, { populations: [] });
});

test("secondary-store catalogs use the SDK's string payload contract", async () => {
  for (const kind of ["items", "offers"]) {
    const response = await fetch(
      `${baseUrl}/v1/spaces/30101a43-422c-4c6b-ab19-e6ea319a5dfa/${kind}/all`,
    );
    assert.equal(response.status, 200);
    const body = await response.json();
    const field = kind === "items" ? "compressedItems" : "compressedOffers";
    const { gunzipSync } = await import("node:zlib");
    const payload = gunzipSync(Buffer.from(body[field], "base64")).toString("utf8");
    assert.ok(Array.isArray(JSON.parse(payload)[kind]));
    assert.match(body.lastModified, /\.\d{7}Z$/u);
    assert.equal(
      body.sha256,
      createHash("sha256").update(payload, "utf8").digest("hex"),
    );
    assert.equal(
      body.md5,
      createHash("md5").update(payload, "utf8").digest("hex"),
    );
  }
});

test("event documents have the root types required by the SDK parsers", async () => {
  const configResponse = await fetch(
    `${baseUrl}/v1/spaces/30101a43-422c-4c6b-ab19-e6ea319a5dfa/configs/events`,
  );
  assert.equal(configResponse.status, 200);
  const cfg = await configResponse.json();
  assert.equal(typeof cfg.publicConfig.sendPeriodSeconds, "number");
  assert.equal(typeof cfg.publicConfig.playtimeEventPeriodSeconds, "number");
  assert.equal(typeof cfg.publicConfig.hmacEnabled, "boolean");
  assert.ok(Array.isArray(cfg.types));
  assert.ok(cfg.types.length > 0, "native parser rejects an empty type set");

  const definitionsResponse = await fetch(
    `${baseUrl}/v1/spaces/30101a43-422c-4c6b-ab19-e6ea319a5dfa/eventsDefinitions`,
  );
  assert.equal(definitionsResponse.status, 200);
  const definitions = await definitionsResponse.json();
  assert.ok(definitions.attributes.length > 0);
  assert.ok(definitions.compositions.length > 0);
  assert.ok(Array.isArray(definitions.signals));
  assert.ok(definitions.compositions.some(c => cfg.types.includes(c.name)));
  const attributes = new Set(definitions.attributes.map(a => a.name));
  for (const c of definitions.compositions) {
    for (const attribute of c.customAttributes) assert.ok(attributes.has(attribute));
  }
  const mappingResponse = await fetch(
    `${baseUrl}/v1/spaces/30101a43-422c-4c6b-ab19-e6ea319a5dfa/configs/primarystore`,
  );
  assert.deepEqual(await mappingResponse.json(), { mappings: [] });
});

test("expired inventory cleanup returns an empty successful response", async () => {
  const response = await fetch(
    `${baseUrl}/v1/profiles/c0d3c0d3-c0d3-c0d3-c0d3-c0d3c0d3c0d3/inventory/expiredDetails`,
    { method: "DELETE" },
  );
  assert.equal(response.status, 204);
  assert.equal(await response.text(), "");
});

test("player inventory returns the collection shape required by the SDK", async () => {
  const response = await fetch(
    `${baseUrl}/v1/profiles/c0d3c0d3-c0d3-c0d3-c0d3-c0d3c0d3c0d3/inventory`,
  );
  assert.equal(response.status, 200);
  assert.deepEqual(await response.json(), { items: [] });
});

test("oversized bodies are rejected", async () => {
  const response = await fetch(`${baseUrl}/too-large`, {
    method: "POST",
    body: "x".repeat(65),
  });
  assert.equal(response.status, 413);
  assert.equal((await response.json()).error, "request_too_large");
});

test("sensitive request headers are redacted", () => {
  assert.deepEqual(
    redactHeaders({ authorization: "Bearer secret", "user-agent": "test" }),
    { authorization: "[REDACTED]", "user-agent": "test" },
  );
});
