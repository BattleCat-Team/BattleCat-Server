import fs from "node:fs";
import path from "node:path";
import process from "node:process";
import { fileURLToPath } from "node:url";
import { publicEndpoints } from "./endpoints.js";
import buildPolicy from "./build-policy.cjs";

const moduleDirectory = path.dirname(fileURLToPath(import.meta.url));
export const projectDirectory = path.resolve(moduleDirectory, "..");

function loadEnvFile(filePath) {
  if (!fs.existsSync(filePath)) return;

  for (const rawLine of fs.readFileSync(filePath, "utf8").split(/\r?\n/u)) {
    const line = rawLine.trim();
    if (!line || line.startsWith("#")) continue;

    const separator = line.indexOf("=");
    if (separator < 1) continue;

    const key = line.slice(0, separator).trim();
    let value = line.slice(separator + 1).trim();
    if (
      (value.startsWith('"') && value.endsWith('"')) ||
      (value.startsWith("'") && value.endsWith("'"))
    ) {
      value = value.slice(1, -1);
    }
    if (process.env[key] === undefined) process.env[key] = value;
  }
}

function booleanValue(name, fallback) {
  const value = process.env[name];
  if (value === undefined) return fallback;
  return ["1", "true", "yes", "on"].includes(value.toLowerCase());
}

function integerValue(name, fallback, minimum, maximum) {
  const value = Number.parseInt(process.env[name] ?? String(fallback), 10);
  if (!Number.isInteger(value) || value < minimum || value > maximum) {
    throw new Error(`${name} must be an integer between ${minimum} and ${maximum}`);
  }
  return value;
}

function resolveFromProject(value) {
  return path.resolve(projectDirectory, value);
}

export function loadConfig(overrides = {}) {
  loadEnvFile(path.join(projectDirectory, ".env"));

  const config = {
    host: process.env.HOST ?? "127.0.0.1",
    port: integerValue("PORT", 443, 0, 65535),
    // Native WebSocket upgrade requires HTTP/1.1 on a separate port from REST.
    wsPort: integerValue("WS_PORT", 8443, 0, 65535),
    tlsCert: resolveFromProject(
      process.env.TLS_CERT ?? "../certs/probe-server.pem",
    ),
    tlsKey: resolveFromProject(
      process.env.TLS_KEY ?? "../certs/probe-server-key.pem",
    ),
    routesFile: resolveFromProject(process.env.ROUTES_FILE ?? "./config/routes.json"),
    logFile: resolveFromProject(process.env.LOG_FILE ?? "./logs/backend.ndjson"),
    logLevel: process.env.LOG_LEVEL ?? "info",
    authDataDirectory: resolveFromProject(process.env.AUTH_DATA_DIRECTORY ?? "./data"),
    authMode: process.env.AUTH_MODE ?? "open",
    allowedBuilds: process.env.XD_ALLOWED_BUILDS ?? "all",
    serverName: process.env.SERVER_NAME ?? "XDefiant Revival",
    publicBackendUrl: process.env.PUBLIC_BACKEND_URL ?? "",
    publicWebSocketUrl: process.env.PUBLIC_WEBSOCKET_URL ?? "",
    publicAddress: process.env.XD_PUBLIC_ADDRESS ?? "127.0.0.1",
    proxyListPort: integerValue("XD_PROXY_LIST_PORT", 11001, 1, 65535),
    keyStorePort: integerValue("XD_KEY_STORE_PORT", 11000, 1, 65535),
    registrationEnabled: booleanValue("REGISTRATION_ENABLED", true),
    sessionSeconds: integerValue("SESSION_SECONDS", 86400, 60, 604800),
    discoveryMode: booleanValue("DISCOVERY_MODE", true),
    discoveryStatus: integerValue("DISCOVERY_STATUS", 200, 100, 599),
    maxBodyBytes: integerValue("MAX_BODY_BYTES", 1_048_576, 1, 16_777_216),
    diagnosticSessionDelayMs: integerValue("DIAGNOSTIC_SESSION_DELAY_MS", 0, 0, 10_000),
    // Immediate local replies make startup tasks restart within one frame and spin.
    responseLatencyMs: integerValue("RESPONSE_LATENCY_MS", 250, 0, 5000),
    logRequestBodies: booleanValue("LOG_REQUEST_BODIES", false),
    logResponseBodies: booleanValue("LOG_RESPONSE_BODIES", false),
    useTls: true,
    ...overrides,
  };
  if (!["open", "accounts"].includes(config.authMode)) throw new Error("AUTH_MODE must be 'open' or 'accounts'");
  config.allowedBuilds = buildPolicy.parseAllowedBuilds(config.allowedBuilds);
  config.endpoints = publicEndpoints(config);

  if (config.useTls) {
    for (const [label, filePath] of [
      ["TLS certificate", config.tlsCert],
      ["TLS private key", config.tlsKey],
    ]) {
      if (!fs.existsSync(filePath)) throw new Error(`${label} not found: ${filePath}`);
    }
  }

  return Object.freeze(config);
}

export function loadRoutes(filePath) {
  const parsed = JSON.parse(fs.readFileSync(filePath, "utf8"));
  if (!parsed || !Array.isArray(parsed.routes)) {
    throw new Error(`Invalid routes file: ${filePath}`);
  }

  const routes = new Map();
  for (const route of parsed.routes) {
    if (!route || typeof route.method !== "string" || typeof route.path !== "string") {
      throw new Error("Every route needs string fields 'method' and 'path'");
    }
    const status = route.status ?? 200;
    if (!Number.isInteger(status) || status < 100 || status > 599) {
      throw new Error(`Invalid status for ${route.method} ${route.path}`);
    }
    routes.set(`${route.method.toUpperCase()} ${route.path}`, { ...route, status });
  }
  return routes;
}
