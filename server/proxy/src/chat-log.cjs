"use strict";
// chat.ndjson: the text of team and match chat, kept for a short window so moderation
// can review a report. One file per UTC day; files past the retention window are deleted.
// Writes are asynchronous so disk I/O never stalls the proxy.
const fs = require("node:fs");
const path = require("node:path");
const readline = require("node:readline");

const DAY_FILE = /^chat-(\d{4}-\d{2}-\d{2})\.ndjson$/u;
/// The most messages of one player an answer carries, the newest.
const MAX_READ = 500;
const CHANNELS = { pvpall: "all", pvpa: "team", pvpb: "team", qca: "quick", qcb: "quick" };

const RETENTION_MS = 48 * 60 * 60 * 1000;

function createChatLog(directory, { clock = Date.now, retentionMs = RETENTION_MS } = {}) {
  fs.mkdirSync(directory, { recursive: true });
  let day = "";
  let stream = null;

  function prune(now) {
    const cutoff = now - retentionMs;
    for (const name of fs.readdirSync(directory)) {
      const match = DAY_FILE.exec(name);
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
  /// A player's messages of the retention window, oldest first. `blocked` ones were sent during a chat ban.
  write.read = async (profile) => {
    const cutoff = new Date(clock() - retentionMs).toISOString();
    const messages = [];
    for (const name of fs.readdirSync(directory).filter((name) => DAY_FILE.test(name)).sort()) {
      const lines = readline.createInterface({ input: fs.createReadStream(path.join(directory, name)), crlfDelay: Infinity });
      for await (const line of lines) {
        if (!line.includes(profile)) continue;
        let entry;
        // The writer may be in the middle of the last line.
        try { entry = JSON.parse(line); } catch { continue; }
        if (entry.profile !== profile || entry.utc < cutoff) continue;
        const [, channel, match] = entry.room.split("_");
        messages.push({ utc: entry.utc, channel: CHANNELS[channel.toLowerCase()] ?? channel, match, text: entry.text, blocked: entry.blocked === true });
        if (messages.length > MAX_READ) messages.shift();
      }
    }
    return { hours: retentionMs / 3_600_000, messages };
  };
  write.close = () => new Promise((resolve) => (stream ? stream.end(resolve) : resolve()));
  return write;
}

module.exports = { createChatLog };
