import { test } from "node:test";
import assert from "node:assert/strict";
import { spaceParameters } from "../src/ubiservices/config.js";
import fs from "node:fs";
import path from "node:path";
import policy from "../src/build-policy.cjs";

test("Play categories use the feature names actually present in each client build", () => {
  const fields = build => spaceParameters(["battlecat-baseFeatureSwitches"],build).parameters["battlecat-baseFeatureSwitches"].fields;
  const s2 = fields("s02_65"), s3 = fields("main_1963");
  for (const field of ["playCasual","playShootingGallery"]) {
    assert.equal(s2[field],true); assert.equal(s3[field],true);
  }
  assert.equal(s2.playPvE,undefined); assert.equal(s2.playHighlightedMode,undefined);
  assert.equal(s2.playCustomMatch,undefined); assert.equal(s3.playCustomMatch,undefined);
  assert.equal(s3.playPvE,undefined); assert.equal(s3.playHighlightedMode,true);
  assert.equal(s2.playScreenWithNewModeShortcut,undefined); assert.equal(s3.playScreenWithNewModeShortcut,true);
  for (const build of policy.BUILDS) {
    const profile = JSON.parse(fs.readFileSync(path.join(policy.DATA_DIRECTORY,"builds",build.name,"build.json"),"utf8"));
    const catalog = JSON.parse(fs.readFileSync(path.join(policy.DATA_DIRECTORY,"builds",build.name,"matchmaking.json"),"utf8"));
    assert.deepEqual(profile.worldInfo.menuSwitches.filter(k => k.startsWith("play")).sort(),[...catalog.features].sort());
  }
});
