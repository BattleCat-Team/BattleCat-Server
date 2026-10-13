import assert from "node:assert/strict";
import { test } from "node:test";
import { advertisedResponse, publicEndpoints } from "../src/endpoints.js";
import { matchDynamic } from "../src/handlers.js";

test("remote configuration publishes operator addresses in SDK and notification contracts", () => {
  const endpoints = publicEndpoints({ publicBackendUrl: "https://community.example:9443",
    publicWebSocketUrl: "wss://notifications.example:9444", publicAddress: "192.0.2.10",
    proxyListPort: 12001, keyStorePort: 12000 });
  for (const path of [
    "/v2/applications/local/parameters?parameterGroups=us-sdkClientUrls,us-sdkClientUrlsPlaceholders,battlecat-serverEnvironmentSettings",
    "/v2/spaces/local/parameters?parameterGroups=us-sdkClientUrls",
    "/v3/profiles/connections/local", "/v2/spaces/local/localization/all",
  ]) {
    const result = advertisedResponse(matchDynamic("GET", new URL(path, endpoints.origin), {}), endpoints);
    const text = JSON.stringify(result.body);
    assert.equal(text.includes("127.0.0.1"), false);
    assert.equal(text.includes("public-ubiservices.ubi.com"), false);
    assert.ok(text.includes("community.example:9443"));
  }
  const config = advertisedResponse(matchDynamic("GET", new URL(
    "/v2/applications/local/parameters?parameterGroups=battlecat-serverEnvironmentSettings", endpoints.origin), {}), endpoints);
  assert.equal(config.body.parameters["battlecat-serverEnvironmentSettings"].fields.ProxylistServerAddress, "192.0.2.10:12001");
  assert.equal(config.body.parameters["battlecat-serverEnvironmentSettings"].fields.PublicKeyStoreAddress, "192.0.2.10:12000");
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
  assert.equal(result.body.getUrl, "https://other.example/file");
});

test("session responses report the caller address provided by the transport", () => {
  const session = matchDynamic("POST", new URL("https://local.invalid/v3/profiles/sessions"), {}, { clientIp: "192.0.2.30" });
  assert.equal(session.body.clientIp, "192.0.2.30");
});
