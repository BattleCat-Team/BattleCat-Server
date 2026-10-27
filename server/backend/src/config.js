import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import serverConfig from "../../config.cjs";
import { publicEndpoints } from "./endpoints.js";

const moduleDirectory = path.dirname(fileURLToPath(import.meta.url));
export const projectDirectory = path.resolve(moduleDirectory, "..");

export function loadConfig(overrides = {}) {
  const config = { ...serverConfig.loadServerConfig(path.resolve(projectDirectory, "..")).backend, ...overrides };
  config.endpoints = publicEndpoints(config);
  if (config.useTls) {
    for (const [label, filePath] of [["TLS certificate", config.tlsCert], ["TLS private key", config.tlsKey]]) {
      if (!fs.existsSync(filePath)) throw new Error(`${label} not found: ${filePath}`);
    }
  }
  return Object.freeze(config);
}
