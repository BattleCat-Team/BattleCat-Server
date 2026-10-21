import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { test } from "node:test";
import { createAuthService } from "../src/auth/service.js";
import { createEntityService } from "../src/ubiservices/entities.js";

const SPACE = "30101a43-422c-4c6b-ab19-e6ea319a5dfa";
const url = (target) => new URL(target, "https://public-ubiservices.ubi.com");
const body = (value) => Buffer.from(JSON.stringify(value), "utf8");

test("the first-boot save persists per profile across restarts", async t => {
  const directory = fs.mkdtempSync(path.join(os.tmpdir(), "revival entities "));
  let auth = createAuthService({ directory, mode: "open" });
  t.after(async () => { await auth.close(); fs.rmSync(directory, { recursive: true, force: true }); });
  const player = { userId: auth.connect("Phantom", "127.0.0.1").user.id };
  const other = { userId: auth.connect("Cleaner", "127.0.0.1").user.id };
  const list = (service, identity) => service("GET", url(`/v2/profiles/entities?spaceId=${SPACE}&offset=0&limit=10`), identity);
  const save = { profileId: player.userId, spaceId: SPACE, type: "GeneralProfileSave", name: "GeneralProfileSave",
    tags: [], obj: { has_completed_first_boot: true } };

  let entities = createEntityService(auth);
  assert.deepEqual(list(entities, undefined).body, { entities: [] }, "FirstBoot needs the envelope without an identity");
  assert.deepEqual(list(entities, player).body, { entities: [] });
  const created = entities("POST", url("/v2/profiles/entities"), player, body(save));
  assert.equal(created.status, 200);
  assert.deepEqual(created.body.obj, { has_completed_first_boot: true });
  // Saving the same type and name again replaces it instead of adding a second save.
  const again = entities("POST", url("/v2/profiles/entities"), player, body(save));
  assert.equal(again.body.entityId, created.body.entityId);
  assert.equal(again.body.revision, 2);

  await auth.close();
  auth = createAuthService({ directory, mode: "open" });
  entities = createEntityService(auth);
  const stored = list(entities, player).body.entities;
  assert.equal(stored.length, 1);
  assert.deepEqual(stored[0].obj, { has_completed_first_boot: true });
  assert.deepEqual(list(entities, other).body, { entities: [] }, "saves belong to their profile");

  assert.equal(entities("POST", url("/v2/profiles/entities"), other, body(save)).status, 403);
  assert.equal(entities("PUT", url(`/v2/profiles/entities/${created.body.entityId}`), other, body({ obj: {} })).status, 404);
  const updated = entities("PUT", url(`/v2/profiles/entities/${created.body.entityId}`), player,
    body({ obj: { has_completed_first_boot: true, extra: 1 } }));
  assert.deepEqual(updated.body.obj, { has_completed_first_boot: true, extra: 1 });
  for (const invalid of ["{", "[]", JSON.stringify({ ...save, obj: [] }), JSON.stringify({ ...save, type: "" })])
    assert.equal(entities("POST", url("/v2/profiles/entities"), player, Buffer.from(invalid)).status, 400, invalid);
  assert.equal(entities("POST", url("/v2/profiles/entities"), undefined, body(save)).status, 401);
  assert.equal(entities("DELETE", url(`/v2/profiles/entities/${created.body.entityId}`), player).status, 204);
  assert.deepEqual(list(entities, player).body, { entities: [] });
});
