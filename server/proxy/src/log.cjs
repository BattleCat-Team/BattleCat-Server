"use strict";
// proxy.ndjson event log. Writes are asynchronous so disk I/O never stalls the proxy.
const fs = require("node:fs");
const path = require("node:path");

function createLog(directory) {
  fs.mkdirSync(directory, { recursive: true });
  const stream = fs.createWriteStream(path.join(directory, "proxy.ndjson"), { flags: "a" });
  stream.on("error", () => {});
  const log = (event, fields = {}) => {
    if (stream.writableLength > 1_048_576) return;
    stream.write(JSON.stringify({ utc: new Date().toISOString(), event, ...fields }) + "\n");
  };
  log.directory = directory;
  log.close = () => new Promise((resolve) => stream.end(resolve));
  return log;
}

/// Appends a connection's decrypted bytes to <port>-<id>.bin.
function createCapture(directory, port, id) {
  const stream = fs.createWriteStream(path.join(directory, `${port}-${id}.bin`), { flags: "a" });
  stream.on("error", () => {});
  return { write: (data) => stream.write(data), close: () => stream.end() };
}

module.exports = { createLog, createCapture };
