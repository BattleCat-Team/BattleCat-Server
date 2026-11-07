import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { spawnSync } from "node:child_process";
import { createRequire } from "node:module";
import { fileURLToPath, pathToFileURL } from "node:url";
import { test } from "node:test";
import { loadSettings } from "../../proxy/src/settings.cjs";

const require = createRequire(import.meta.url);
const source = fileURLToPath(new URL("../..", import.meta.url));

function server(t) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "revival config "));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  for (const name of ["config.cjs", "data-packs.cjs", "backend/src/build-policy.cjs", "backend/src/store-items.cjs",
    "backend/src/config.js", "backend/src/endpoints.js", "backend/package.json"]) {
    const target = path.join(root, name);
    fs.mkdirSync(path.dirname(target), { recursive: true });
    fs.copyFileSync(path.join(source, name), target);
  }
  const build = path.join(root, "data/builds/test");
  fs.mkdirSync(build, { recursive: true });
  fs.writeFileSync(path.join(build, "build.json"), JSON.stringify({ appBuildId: "test_build", codec: "season3", defaultPort: 20002 }));
  fs.writeFileSync(path.join(build, "store-items.json"), JSON.stringify({ items: [{ category: "Outfits" }] }));
  fs.writeFileSync(path.join(root, "server.ini"), `[Server]
Name=Configuration test
Mode=accounts
ListenAddress=0.0.0.0
PublicAddress=192.0.2.10
BackendPort=9443
WebSocketPort=9444
KeyStorePort=12000
ProxyListPort=12001
ProxyPort=12005
PublicWebSocketURL=wss://notifications.example
[Backend]
DataDirectory=shared/accounts
RegistrationEnabled=false
SessionSeconds=3600
MaxBodyBytes=8192
ResponseLatencyMs=17
DiscoveryMode=false
DiscoveryStatus=404
[TLS]
CertificateDirectory=credentials
Certificate=community.pem
PrivateKey=community-key.pem
[Logging]
LogDirectory=diagnostics
Level=warn
RequestBodies=false
ResponseBodies=false
ProxyCapture=true
GameServerTrace=quinn=debug
`);
  return root;
}

function backend(root, environment = {}) {
  const url = pathToFileURL(path.join(root, "backend/src/config.js")).href;
  const script = `import { loadConfig } from ${JSON.stringify(url)}; console.log(JSON.stringify(loadConfig({ useTls: false })));`;
  const result = spawnSync(process.execPath, ["--input-type=module", "-e", script], {
    cwd: os.tmpdir(), env: { SystemRoot: process.env.SystemRoot, ...environment }, encoding: "utf8",
  });
  assert.equal(result.status, 0, result.stderr);
  return JSON.parse(result.stdout);
}

test("direct backend startup reads the server's INI and ignores the retired .env", t => {
  const root = server(t);
  fs.writeFileSync(path.join(root, "backend/.env"), "HOST=127.0.0.9\nPORT=12345\nAUTH_DATA_DIRECTORY=wrong-accounts\n");
  const config = backend(root);
  assert.equal(config.serverName, "Configuration test");
  assert.equal(config.host, "0.0.0.0");
  assert.equal(config.port, 9443);
  assert.equal(config.wsPort, 9444);
  assert.equal(config.authMode, "accounts");
  assert.deepEqual(config.allowedBuilds, ["test_build"]);
  assert.equal(config.authDataDirectory, path.join(root, "shared/accounts"));
  assert.equal(config.registrationEnabled, false);
  assert.equal(config.sessionSeconds, 3600);
  assert.equal(config.maxBodyBytes, 8192);
  assert.equal(config.responseLatencyMs, 17);
  assert.equal(config.discoveryMode, false);
  assert.equal(config.discoveryStatus, 404);
  assert.equal(config.tlsCert, path.join(root, "credentials/community.pem"));
  assert.equal(config.tlsKey, path.join(root, "credentials/community-key.pem"));
  assert.equal(config.logFile, path.join(root, "diagnostics/backend.ndjson"));
  assert.equal(config.logLevel, "warn");
  assert.equal(config.logRequestBodies, false);
  assert.equal(config.logResponseBodies, false);
  assert.equal(config.endpoints.origin, "https://192.0.2.10:9443");
  assert.equal(config.endpoints.websocketUrl, "wss://notifications.example/v1/websocket");
  assert.equal(config.endpoints.proxyList, "192.0.2.10:12001");
  assert.equal(config.endpoints.keyStore, "192.0.2.10:12000");
});

test("the service launcher gives backend and proxy the same account, TLS and endpoint settings", t => {
  const root = server(t);
  const shared = require(path.join(root, "config.cjs"));
  const config = shared.loadServerConfig(root, {});
  const logs = path.join(root, "diagnostics/session-test");
  const environment = shared.sessionEnvironment(logs, { XD_MATCHMAKING_KEY: "ab".repeat(32) }, config);
  const proxy = loadSettings(environment);
  const direct = backend(root);
  const launched = backend(root, environment);
  assert.deepEqual(launched, { ...direct, logFile: path.join(logs, "backend.ndjson") });
  assert.equal(proxy.authDirectory, launched.authDataDirectory);
  assert.equal(proxy.authMode, launched.authMode);
  assert.equal(proxy.listenAddress, launched.host);
  assert.equal(proxy.publicAddress, launched.publicAddress);
  assert.equal(proxy.proxyListPort, launched.proxyListPort);
  assert.equal(proxy.keyStorePort, launched.keyStorePort);
  assert.equal(proxy.certDirectory, config.certDirectory);
  assert.equal(proxy.capture, true);
  assert.equal(environment.XD_GAMESERVER_TRACE, "quinn=debug");
  assert.equal(environment.XD_GAMESERVER_ENDPOINTS, "test_build=192.0.2.10:20002");
});
