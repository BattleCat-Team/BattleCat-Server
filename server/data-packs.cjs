"use strict";
// A build is served only with its data pack installed: map data baked from the game files. The panel
// installs a published pack and records it in data/packs/<build folder>.json (the client build ID and each
// `<kind>/<file>` with its SHA-256, stored at data/<kind>/<build folder>/<file>); a package built from the
// maintainer's own baked data records it there as version 0.
const fs = require("node:fs");
const path = require("node:path");
const { createHash } = require("node:crypto");

/// The build's installed pack, or null.
function installedPack(dataDirectory, build) {
  const file = path.join(dataDirectory, "packs", `${build.name}.json`);
  return fs.existsSync(file) ? JSON.parse(fs.readFileSync(file, "utf8")) : null;
}

/// The pack's files that are absent or differ from the installed ones.
function missingFiles(dataDirectory, build, pack) {
  return Object.entries(pack.files).filter(([name, sha256]) => {
    const [kind, file] = name.split("/");
    const stored = path.join(dataDirectory, kind, build.name, file);
    return !fs.existsSync(stored) || createHash("sha256").update(fs.readFileSync(stored)).digest("hex") !== sha256;
  }).map(([name]) => name);
}

/// The allowed builds whose pack is installed, and the others with the reason.
function servedBuilds(builds, allowed, dataDirectory) {
  const served = [], unserved = [];
  for (const build of builds.filter(build => allowed.includes(build.appBuildId))) {
    const pack = installedPack(dataDirectory, build);
    if (pack?.build === build.appBuildId && !missingFiles(dataDirectory, build, pack).length) served.push(build.appBuildId);
    else unserved.push({ build: build.name, reason: pack ? "its data pack is incomplete or changed" : "its data pack is not installed" });
  }
  return { served, unserved };
}

module.exports = { installedPack, missingFiles, servedBuilds };
