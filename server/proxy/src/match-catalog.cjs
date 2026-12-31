"use strict";
const fs = require("node:fs");
const path = require("node:path");
const { DATA_DIRECTORY, BUILDS } = require("../../backend/src/build-policy.cjs");

/// The most players of a match, twice the game server's limit of a team.
const MAX_PLAYERS = 24;

function nativeGuid(id) {
  const bytes = Buffer.alloc(16);
  bytes.writeBigUInt64LE(BigInt(`0x${id.slice(0, 16)}`));
  bytes.writeBigUInt64LE(BigInt(`0x${id.slice(16)}`), 8);
  return bytes;
}

function readCatalog(build) {
  const catalog = JSON.parse(fs.readFileSync(path.join(DATA_DIRECTORY, "builds", build.name, "matchmaking.json"), "utf8"));
  const guid = value => typeof value === "string" && /^[0-9A-F]{32}$/u.test(value) && value !== "0".repeat(32);
  const key = value => typeof value === "string" && /^[a-z0-9-]{1,32}$/u.test(value);
  const label = value => typeof value === "string" && value.length > 0 && Buffer.byteLength(value) <= 128;
  if (!Array.isArray(catalog.modes) || !catalog.modes.length || catalog.modes.length > 64 ||
      !Array.isArray(catalog.maps) || !catalog.maps.length || catalog.maps.length > 128)
    throw Error(`Invalid matchmaking catalog for ${build.name}`);
  if (!guid(catalog.randomVoteId)) throw Error(`Invalid random ballot UID for ${build.name}`);
  const modes = new Set(), playlists = new Set(), maps = new Set();
  for (const mode of catalog.modes) {
    if (!Number.isInteger(mode.nativeType) || mode.nativeType < 0 || mode.nativeType > 255 ||
        !key(mode.key) || !label(mode.name) || !guid(mode.id) || !guid(mode.playlist) || !guid(mode.label) ||
        !Number.isInteger(mode.labelVersion) || mode.labelVersion < 0 || mode.labelVersion > 0xffffffff ||
        (mode.base !== undefined && (!modes.has(mode.base) || !(mode.variantType > 0))) ||
        modes.has(mode.key) || playlists.has(mode.playlist)) throw Error(`Invalid matchmaking mode for ${build.name}`);
    modes.add(mode.key); playlists.add(mode.playlist);
    if (mode.rules && (!Array.isArray(mode.rules.stateDurationsMs) || mode.rules.stateDurationsMs.length !== 22 ||
        mode.rules.stateDurationsMs[0] !== 0 || mode.rules.stateDurationsMs.some(n => !Number.isSafeInteger(n) || n < 0 || n > 604800000) ||
        [4, 8, 9, 11].some(i => mode.rules.stateDurationsMs[i] <= 0) ||
        !Number.isInteger(mode.rules.scoreLimit) || mode.rules.scoreLimit <= 0 || mode.rules.scoreLimit > 0x7fffffff))
      throw Error(`Invalid match rules for ${build.name}/${mode.key}`);
  }
  for (const map of catalog.maps) {
    if (!guid(map.label) || !Number.isInteger(map.labelVersion) || map.labelVersion < 0 ||
        !/^[0-9A-F]{32}$/u.test(map.description) || !Number.isInteger(map.descriptionVersion) || map.descriptionVersion < 0 ||
        !key(map.key) || !label(map.name) || !guid(map.id) || !guid(map.world) || maps.has(map.key) ||
        !Array.isArray(map.modes) || !map.modes.length || map.modes.some(mode => !modes.has(mode)))
      throw Error(`Invalid matchmaking map for ${build.name}`);
    maps.add(map.key);
    if (map.loading) {
      const { environment, streamTags: layers, navmeshStates: navigation, spawns } = map.loading;
      const bounded = (n, max) => Number.isInteger(n) && n >= 0 && n <= max;
      if (!guid(environment) || !Array.isArray(layers) || !layers.length || layers.length > 128 ||
          layers.some(n => !bounded(n, 4095)) || new Set(layers).size !== layers.length ||
          !Array.isArray(navigation) || !navigation.length || navigation.length > 32 ||
          navigation.some(n => !Number.isSafeInteger(n.id) || n.id <= 0 || !bounded(n.stage, 65535)) ||
          !spawns || typeof spawns !== "object" || Array.isArray(spawns) || !Object.keys(spawns).length)
        throw Error(`Invalid map loading data for ${build.name}/${map.key}`);
      for (const [mode, teams] of Object.entries(spawns)) {
        if (!map.modes.includes(mode) || !Array.isArray(teams) || teams.length !== 2 ||
            teams.some(team => !Array.isArray(team) || team.length !== 6 || team.some(p =>
              !Array.isArray(p.position) || p.position.length !== 3 ||
              [...p.position, p.angle].some(n => !Number.isFinite(n) || Math.abs(n) > 100000))))
          throw Error(`Invalid team spawns for ${build.name}/${map.key}/${mode}`);
      }
    }
  }
  for (const list of catalog.playlists) {
    if (!key(list.key) || !label(list.name) || !guid(list.id) || !guid(list.label) ||
        !Number.isInteger(list.labelVersion) || ![3, 6, 7].includes(list.screen) ||
        !Number.isInteger(list.minimumPlayers) || !Number.isInteger(list.maximumPlayers) ||
        list.minimumPlayers < 2 || list.maximumPlayers > (list.screen === 6 ? 6 : MAX_PLAYERS) ||
        list.minimumPlayers > list.maximumPlayers || list.maximumPlayers % 2 ||
        !list.modes.length || list.modes.some(mode => !modes.has(mode)) ||
        !list.maps.length || list.maps.some(map => !maps.has(map))) throw Error(`Invalid playlist for ${build.name}`);
  }
  return { build: build.appBuildId, name: build.name, ...catalog };
}

const CATALOGS = BUILDS.map(readCatalog);

function objectivesReady(rules, loading) {
  const attackObjective = rules.escort ? loading.escort : loading.zoneControl;
  return (!rules.attackDefend || Boolean(attackObjective))
    && (!rules.capturePoints || Boolean(loading.domination))
    && (!rules.occupy || Boolean(loading.occupy))
    && (!rules.bomb || Boolean(loading.bomb));
}

/** A variant plays on its base mode's spawns. */
function modeSpawns(catalog, map, key) {
  return map.loading?.spawns[catalog.modes.find(m => m.key === key).base ?? key];
}

/** Maps and modes the catalog's `disabled` lists take out of play (menus, votes and custom lobbies). */
function isDisabled(catalog, kind, key) {
  return Boolean(catalog.disabled?.[kind]?.includes(key));
}

/** The modes a map can host: the mode's spawns, reconstructed rules and objectives. */
function playableModes(catalog, map) {
  if (isDisabled(catalog, "maps", map.key)) return [];
  return map.modes.filter(mode => {
    if (isDisabled(catalog, "modes", mode)) return false;
    const rules = catalog.modes.find(m => m.key === mode).rules;
    return Boolean(modeSpawns(catalog, map, mode) && rules && objectivesReady(rules, map.loading));
  });
}

module.exports = { CATALOGS, MAX_PLAYERS, nativeGuid, objectivesReady, modeSpawns, playableModes, isDisabled };
