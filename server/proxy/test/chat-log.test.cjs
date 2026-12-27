"use strict";
const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const { createChatLog } = require("../src/chat-log.cjs");

function tempDir() {
  return fs.mkdtempSync(path.join(os.tmpdir(), "chatlog-"));
}
const day = key => Date.parse(`${key}T12:00:00.000Z`);

test("chat log writes one file per day and keeps entries for its window", async () => {
  const dir = tempDir();
  let now = day("2026-01-01");
  const write = createChatLog(dir, { clock: () => now });
  write({ room: "system_qcA_m", profile: "p1", text: "one" });
  now = day("2026-01-02");
  write({ room: "system_qcA_m", profile: "p1", text: "two" });
  await write.close();

  assert.deepEqual(fs.readdirSync(dir).sort(), ["chat-2026-01-01.ndjson", "chat-2026-01-02.ndjson"]);
  const first = fs.readFileSync(path.join(dir, "chat-2026-01-01.ndjson"), "utf8").trim();
  const entry = JSON.parse(first);
  assert.equal(entry.text, "one");
  assert.equal(entry.utc, new Date(day("2026-01-01")).toISOString());
});

test("chat log deletes day files older than the retention window", async () => {
  const dir = tempDir();
  // Stale files from earlier days, fully closed so the window decides their fate.
  for (const key of ["2026-01-01", "2026-01-02", "2026-01-03"])
    fs.writeFileSync(path.join(dir, `chat-${key}.ndjson`), "{}\n");
  fs.writeFileSync(path.join(dir, "keep-me.txt"), "unrelated");

  let now = day("2026-01-04"); // cutoff = Jan 02 12:00; Jan 01 is older, Jan 02/03 are not.
  const write = createChatLog(dir, { clock: () => now, retentionMs: 48 * 60 * 60 * 1000 });
  write({ room: "r", profile: "p", text: "new" });
  await write.close();

  assert.deepEqual(fs.readdirSync(dir).sort(),
    ["chat-2026-01-02.ndjson", "chat-2026-01-03.ndjson", "chat-2026-01-04.ndjson", "keep-me.txt"]);
});
