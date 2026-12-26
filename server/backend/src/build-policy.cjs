const fs = require("node:fs");
const path = require("node:path");

// XD_DATA_DIR is set by the service launcher; running from source uses the repository's data folder.
const serverDirectory = path.resolve(__dirname, "../..");
const packagedData = path.join(serverDirectory, "data");
const DATA_DIRECTORY = path.resolve(process.env.XD_DATA_DIR ||
  (fs.existsSync(packagedData) ? packagedData : path.join(serverDirectory, "../data")));

function readBuilds(directory) {
  const folder = path.join(directory, "builds");
  return fs.readdirSync(folder, { withFileTypes: true })
    .filter(entry => entry.isDirectory())
    .map(entry => entry.name)
    .sort()
    .reverse() // Highest folder name first: season3 before season2.
    .map(name => {
      const profile = JSON.parse(fs.readFileSync(path.join(folder, name, "build.json"), "utf8"));
      return Object.freeze({ name, appBuildId: profile.appBuildId, codec: profile.codec, defaultPort: profile.defaultPort,
        customLoadouts: profile.customLoadouts, rewardsTrack: Boolean(profile.worldInfo?.rewardsTrackSwitches?.length) });
    });
}

const BUILDS = Object.freeze(readBuilds(DATA_DIRECTORY));
const SUPPORTED_BUILDS = Object.freeze(BUILDS.map(build => build.appBuildId));

function findBuild(appBuildId) {
  return BUILDS.find(build => build.appBuildId === appBuildId);
}

function parseAllowedBuilds(value = "all") {
  if (value === "all") return SUPPORTED_BUILDS;
  const builds = Array.isArray(value) ? value : typeof value === "string" ? value.split(",").map(item => item.trim()) : [];
  if (!builds.length || builds.some(build => !SUPPORTED_BUILDS.includes(build)))
    throw new Error("AllowedBuilds must be 'all' or a comma-separated list of supported build IDs: " + SUPPORTED_BUILDS.join(", "));
  return Object.freeze([...new Set(builds)]);
}

module.exports = { DATA_DIRECTORY, BUILDS, SUPPORTED_BUILDS, findBuild, parseAllowedBuilds };
