"use strict";
// chat.ndjson: the text of team and match chat, kept for a short window so moderation
// can review a report. One file per UTC day; files past the retention window are deleted.
// Writes are asynchronous so disk I/O never stalls the proxy.
const fs = require("node:fs");
const path = require("node:path");

const RETENTION_MS = 48 * 60 * 60 * 1000;

function createChatLog(directory, { clock = Date.now, retentionMs = RETENTION_MS } = {}) {
  fs.mkdirSync(directory, { recursive: true });
  let day = "";
  let stream = null;

  function prune(now) {
    const cutoff = now - retentionMs;
    for (const name of fs.readdirSync(directory)) {
      const match = /^chat-(\d{4}-\d{2}-\d{2})\.ndjson$/u.exec(name);
      // Keep a day's file until its last moment is older than the window.
      if (match && Date.parse(`${match[1]}T23:59:59.999Z`) < cutoff) {
        try { fs.rmSync(path.join(directory, name), { force: true }); } catch {}
      }
    }
  }

  function ensure(now) {
    const key = new Date(now).toISOString().slice(0, 10);
    if (key === day) return;
    if (stream) stream.end();
    day = key;
    stream = fs.createWriteStream(path.join(directory, `chat-${key}.ndjson`), { flags: "a" });
    stream.on("error", () => {});
    prune(now);
  }

  const write = (entry) => {
    const now = clock();
    ensure(now);
    if (stream.writableLength > 1_048_576) return;
    stream.write(`${JSON.stringify({ utc: new Date(now).toISOString(), ...entry })}\n`);
  };
  write.close = () => new Promise((resolve) => (stream ? stream.end(resolve) : resolve()));
  return write;
}

module.exports = { createChatLog };
