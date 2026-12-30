import assert from "node:assert/strict";
import { gunzipSync } from "node:zlib";
import test from "node:test";
import { loadCustomQuests, loadQuestTemplates } from "../src/custom-quests.js";
import { buildQuestFiles, createQuestFiles, fillLayout, parseLayout } from "../src/quest-files.js";

const templates = loadQuestTemplates();
const quests = loadCustomQuests();
const layouts = Object.values(templates.files).filter(({ layout }) => layout).map(({ layout }) => Buffer.from(layout, "base64"));

test("layouts are rewritten without loss", () => {
  const original = [{ groupUid: templates.groupUid, skin: { picture: templates.picture } }];
  for (const layout of layouts) assert.ok(fillLayout(layout, templates, original).equals(layout));
});

test("the quest files name every quest and keep no placeholders", () => {
  const many = Array.from({ length: 300 }, (_, index) => ({ ...quests[index % quests.length], id: index + 1 }));
  for (const list of [quests.slice(0, 1), quests, many]) {
    const files = buildQuestFiles(list, templates);
    for (const [path, contents] of Object.entries(files)) {
      const text = contents.toString("latin1");
      assert.doesNotMatch(text, /@(?:includes|rewards|challenges|references|quest-pictures)@?/u, path);
      if (!/graph$|node$/u.test(path)) continue;
      // The game rejects a layout with a list or table that names a value after it.
      parseLayout(contents).values.forEach(({ type, words }, index) => assert.ok(type >>> 1 !== 0 ||
        words.slice(2).every((word) => (word & 3) !== 3 || (word >>> 2) - 3 < index), path));
    }
    const text = (name) => Object.entries(files).find(([path]) => path.endsWith(name))[1].toString();
    assert.equal(text("ar001.mchallenge").match(/^BaseChallengeGroup "bc_custom_quest_/gmu).length, list.length);
    assert.equal(text("settings.juice").match(/BaseChallengeGroup bc_custom_quest_/gu).length, list.length);
    assert.ok(list.every(({ goal }) => text("ar001.mchallenge").includes(goal)));
  }
});

test("the launcher's reply holds every file; without quests there is none", () => {
  const { info, body } = createQuestFiles();
  assert.match(info.sha256, /^[0-9a-f]{64}$/u);
  const files = JSON.parse(body).files;
  assert.deepEqual(files.map(({ path }) => path), Object.keys(templates.files));
  assert.ok(files.every(({ data }) => gunzipSync(Buffer.from(data, "base64")).length > 1000));
  assert.equal(createQuestFiles([]), null);
});
