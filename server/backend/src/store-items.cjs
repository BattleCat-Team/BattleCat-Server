"use strict";
// Each client build's store items (data/builds/<build>/store-items.json, tools/dump-store-items.py)
// and the categories a host can unlock for every player (server.ini [Unlocks]).
const fs = require("node:fs");
const path = require("node:path");
const { BUILDS, DATA_DIRECTORY } = require("./build-policy.cjs");

const STORE_ITEMS = Object.freeze(Object.fromEntries(BUILDS.map(build => [build.appBuildId, Object.freeze(JSON.parse(
  fs.readFileSync(path.join(DATA_DIRECTORY, "builds", build.name, "store-items.json"), "utf8")).items
  .filter(item => item.name !== "Battle Pass XP Booster").map(Object.freeze))])));
const CATEGORIES = Object.freeze([...new Set(Object.values(STORE_ITEMS).flat().map(item => item.category))].sort());

/// The client parses UbiServices item IDs as Windows GUIDs (first three groups little-endian)
/// and compares those bytes with myStoreUID as it lies in memory: high, then low qword, both
/// little-endian.
function storeItemId(store) {
  const bytes = Buffer.alloc(16);
  bytes.writeBigUInt64LE(BigInt(`0x${store.slice(0, 16)}`), 0);
  bytes.writeBigUInt64LE(BigInt(`0x${store.slice(16)}`), 8);
  const hex = (value, digits) => value.toString(16).padStart(digits, "0");
  return `${hex(bytes.readUInt32LE(0), 8)}-${hex(bytes.readUInt16LE(4), 4)}-${hex(bytes.readUInt16LE(6), 4)}-` +
    `${bytes.subarray(8, 10).toString("hex")}-${bytes.subarray(10).toString("hex")}`;
}

/// A comma-separated list of categories; an empty list unlocks nothing.
function parseUnlocks(value) {
  const names = value.split(",").map(item => item.trim()).filter(Boolean);
  const unknown = names.filter(name => !CATEGORIES.includes(name));
  if (unknown.length) throw new Error(`Unknown store item categories: ${unknown.join(", ")}. Known: ${CATEGORIES.join(", ")}`);
  return Object.freeze([...new Set(names)]);
}

module.exports = { STORE_ITEMS, CATEGORIES, storeItemId, parseUnlocks };
