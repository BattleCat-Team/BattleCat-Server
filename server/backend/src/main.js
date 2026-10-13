import process from "node:process";
import { loadConfig, loadRoutes } from "./config.js";
import { createLogger } from "./logger.js";
import { createAuthService } from "./auth/service.js";
import { close, createBackendServer, listen } from "./server.js";
import { closeWebSocket, createWebSocketServer, listenWebSocket } from "./websocket.js";

const config = loadConfig();
const logger = createLogger({ filePath: config.logFile, level: config.logLevel });
const routes = loadRoutes(config.routesFile);
const auth = createAuthService({ directory: config.authDataDirectory,
  mode: config.authMode, allowedBuilds: config.allowedBuilds,
  registrationEnabled: config.registrationEnabled, sessionSeconds: config.sessionSeconds });
const server = createBackendServer({ config, routes, logger, auth });
const wsServer = config.useTls ? createWebSocketServer({ config, logger }) : null;

let shuttingDown = false;
async function shutdown(signal) {
  if (shuttingDown) return;
  shuttingDown = true;
  logger.info("server.stopping", { signal });
  const forcedExit = setTimeout(() => process.exit(1), 10_000).unref();
  try {
    await close(server);
    if (wsServer) await closeWebSocket(wsServer);
    await auth.close();
    await logger.close();
    clearTimeout(forcedExit);
    process.exit(0);
  } catch (error) {
    logger.error("server.shutdown_failed", { message: error.message });
    process.exit(1);
  }
}

process.on("SIGINT", () => void shutdown("SIGINT"));
process.on("SIGTERM", () => void shutdown("SIGTERM"));

try {
  const address = await listen(server, config);
  logger.info("server.started", {
    host: address.address,
    port: address.port,
    protocol: config.useTls ? "https" : "http",
    discoveryMode: config.discoveryMode,
    diagnosticSessionDelayMs: config.diagnosticSessionDelayMs,
    routeCount: routes.size,
  });
  if (wsServer) {
    const wsAddress = await listenWebSocket(wsServer, { host: config.host, port: config.wsPort });
    logger.info("ws.started", { host: wsAddress.address, port: wsAddress.port });
  }
} catch (error) {
  logger.error("server.start_failed", { code: error.code, message: error.message });
  await close(server);
  if (wsServer) await closeWebSocket(wsServer);
  await auth.close();
  await logger.close();
  process.exit(1);
}
