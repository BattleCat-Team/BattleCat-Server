import assert from "node:assert/strict";
import { test } from "node:test";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { advertisedResponse, publicEndpoints } from "../src/endpoints.js";
import { createAuthService } from "../src/auth/service.js";
import { gameSessionResponse } from "../src/auth/game-routes.js";
import { ubiservicesResponse } from "../src/ubiservices/routes.js";

const get = (path, origin) => ubiservicesResponse({ method: "GET", url: new URL(path, origin), headers: {} });

test("remote configuration retains native HTTPS service names and publishes operator socket endpoints", () => {
  const endpoints = publicEndpoints({ publicBackendUrl: "https://community.example:9443",
    publicWebSocketUrl: "wss://notifications.example:9444", publicAddress: "192.0.2.10",
    proxyListPort: 12001, keyStorePort: 12000 });
  for (const path of [
    "/v2/applications/local/parameters?parameterGroups=us-sdkClientUrls,us-sdkClientUrlsPlaceholders,battlecat-serverEnvironmentSettings",
    "/v2/spaces/local/parameters?parameterGroups=us-sdkClientUrls",
    "/v2/spaces/local/localization/all",
  ]) {
    const result = advertisedResponse(get(path, endpoints.origin), endpoints);
    const text = JSON.stringify(result.body);
    assert.equal(text.includes("127.0.0.1"), false);
    assert.ok(text.includes("https://public-ubiservices.ubi.com"));
    assert.equal(text.includes("https://community.example:9443"), false);
  }
  const config = advertisedResponse(get(
    "/v2/applications/local/parameters?parameterGroups=battlecat-serverEnvironmentSettings", endpoints.origin), endpoints);
  assert.equal(config.body.parameters["battlecat-serverEnvironmentSettings"].fields.ProxylistServerAddress, "192.0.2.10:12001");
  assert.equal(config.body.parameters["battlecat-serverEnvironmentSettings"].fields.PublicKeyStoreAddress, "192.0.2.10:12000");
  assert.equal(config.body.parameters["battlecat-serverEnvironmentSettings"].fields.OverrideServerEnvironmentCommandLineArgsIfPresent, true);
  assert.equal(endpoints.origin, "https://community.example:9443");
});

test("public endpoint configuration rejects credentials, paths, insecure transport and wildcard addresses", () => {
  for (const publicBackendUrl of ["http://example.com", "https://user:pass@example.com", "https://example.com/path", "https://example.com?q=1"])
    assert.throws(() => publicEndpoints({ publicBackendUrl }));
  assert.throws(() => publicEndpoints({ publicWebSocketUrl: "ws://example.com" }));
  assert.throws(() => publicEndpoints({ publicAddress: "0.0.0.0" }));
  assert.throws(() => publicEndpoints({ publicAddress: "bad\r\naddress" }));
});

test("endpoint rewriting preserves identity strings and binary localization payloads", () => {
  const endpoints = publicEndpoints({ publicBackendUrl: "https://other.example" });
  const bytes = Buffer.from("https://127.0.0.1");
  const result = advertisedResponse({ status: 200, body: { nameOnPlatform: "https://127.0.0.1",
    username: "https://public-ubiservices.ubi.com", data: bytes, getUrl: "https://127.0.0.1/file" } }, endpoints);
  assert.equal(result.body.nameOnPlatform, "https://127.0.0.1");
  assert.equal(result.body.username, "https://public-ubiservices.ubi.com");
  assert.equal(result.body.data, bytes);
  assert.equal(result.body.getUrl, "https://public-ubiservices.ubi.com/file");
});

test("an IP-hosted backend keeps HTTP API, localization and news media on the launcher-routed service name", () => {
  const endpoints = publicEndpoints({ publicBackendUrl: "https://192.0.2.10", publicAddress: "192.0.2.10" });
  const result = advertisedResponse(get("/v2/applications/local/parameters", endpoints.origin), endpoints);
  const groups = result.body.parameters;
  assert.equal(groups["us-sdkClientUrls"].fields.news, "https://public-ubiservices.ubi.com/{version}/news");
  assert.equal(groups["us-sdkClientUrlsPlaceholders"].fields.baseurl_aws.Standard, "https://public-ubiservices.ubi.com");
  assert.equal(groups["us-sdkClientUrls"].fields.websocketNotifications, "wss://192.0.2.10:8443/v1/websocket");
  const media = advertisedResponse({ status: 200, body: { mediaURL: "https://public-ubiservices.ubi.com/revival/news/media/image.png" } }, endpoints);
  assert.equal(media.body.mediaURL, "https://public-ubiservices.ubi.com/revival/news/media/image.png");
  const localization = advertisedResponse(get("/v2/spaces/local/localization/all", endpoints.origin), endpoints);
  assert.ok(JSON.stringify(localization.body).includes("https://public-ubiservices.ubi.com"));
});

test("session responses report the caller address provided by the transport", async (t) => {
  const directory = fs.mkdtempSync(path.join(os.tmpdir(), "revival-session-ip-"));
  const auth = createAuthService({ directory, mode: "open" });
  t.after(async () => { await auth.close(); fs.rmSync(directory, { recursive: true, force: true }); });
  const ticket = auth.issueBootstrapTicket(auth.connect("Address", "test").accessToken).ticket;
  const session = gameSessionResponse(auth, "POST", { authorization: `Ubi_v1 t=${ticket}`, "ubi-appbuildid": "s02_65" }, "192.0.2.30");
  assert.equal(session.body.clientIp, "192.0.2.30");
});
