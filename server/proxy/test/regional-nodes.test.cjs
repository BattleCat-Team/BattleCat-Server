"use strict";
const { test } = require("node:test");
const assert = require("node:assert/strict");
const { RegionalNodes } = require("../src/regional-nodes.cjs");

test("RegionalNodes picks the least-loaded active node matching region and build", async () => {
  const nodes = new RegionalNodes({
    ask: async () => [
      { id: "n1", name: "US-1", status: "active", region: "US-East", publicAddress: "198.51.100.1", gamePorts: { main_1963: 20003 }, players: 30, lastSeenAt: Date.now() },
      { id: "n2", name: "US-2", status: "active", region: "US-East", publicAddress: "198.51.100.2", gamePorts: { main_1963: 20003 }, players: 8, lastSeenAt: Date.now() },
      { id: "n3", name: "EU-1", status: "active", region: "EU", publicAddress: "203.0.113.5", gamePorts: { main_1963: 20003 }, players: 2, lastSeenAt: Date.now() },
    ],
  });
  await nodes.refresh();
  const picked = nodes.endpointFor("us-east", "main_1963");
  assert.deepEqual(picked, { host: "198.51.100.2", port: 20003, nodeId: "n2", nodeName: "US-2", region: "US-East" });
  assert.equal(nodes.endpointFor("ap-south", "main_1963"), null);
  assert.equal(nodes.endpointFor("us-east", "unknown_build"), null);
});
