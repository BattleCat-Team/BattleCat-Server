const SUPPORTED_BUILDS = Object.freeze(["main_1963", "s02_65"]);

function parseAllowedBuilds(value = "all") {
  if (value === "all") return SUPPORTED_BUILDS;
  const builds = Array.isArray(value) ? value : typeof value === "string" ? value.split(",").map(item => item.trim()) : [];
  if (!builds.length || builds.some(build => !SUPPORTED_BUILDS.includes(build)))
    throw new Error("AllowedBuilds must be 'all' or a comma-separated list of supported build IDs: " + SUPPORTED_BUILDS.join(", "));
  return Object.freeze([...new Set(builds)]);
}

module.exports = { SUPPORTED_BUILDS, parseAllowedBuilds };
