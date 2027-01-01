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

test("chat log reads one player's messages of the window across days", async () => {
  const dir = tempDir();
  let now = day("2026-01-01");
  const write = createChatLog(dir, { clock: () => now });
  write({ room: "system_pvpAll_m", profile: "p1", text: "expired" });
  now = day("2026-01-03");
  write({ room: "system_pvpA_m", profile: "p1", text: "one" });
  write({ room: "system_qcB_m", profile: "p2", text: "mentions p1" });
  await write.close();
  now = day("2026-01-04");
  fs.writeFileSync(path.join(dir, "chat-2026-01-04.ndjson"),
    `${JSON.stringify({ utc: "2026-01-04T11:00:00.000Z", room: "system_pvpAll_m2", profile: "p1", text: "two", blocked: true })}\n{"utc":"p1`);
  assert.deepEqual(await write.read("p1"), { hours: 48, messages: [
    { utc: "2026-01-03T12:00:00.000Z", channel: "team", match: "m", text: "one", blocked: false },
    { utc: "2026-01-04T11:00:00.000Z", channel: "all", match: "m2", text: "two", blocked: true },
  ] });
  assert.deepEqual((await write.read("nobody")).messages, []);
});
