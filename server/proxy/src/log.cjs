"use strict";
// proxy.ndjson event log. Writes are asynchronous so disk I/O never stalls the proxy.
const fs = require("node:fs");
const path = require("node:path");

const MAX_LOG_BYTES = 50 * 1024 * 1024;
const MAX_ROTATED_FILES = 4;

function rotatedPath(filePath, index) {
  const ext = path.extname(filePath);
  const base = filePath.slice(0, filePath.length - ext.length);
  return `${base}.${index}${ext}`;
}

function createLog(directory, { maxFileBytes = MAX_LOG_BYTES, maxRotatedFiles = MAX_ROTATED_FILES } = {}) {
  fs.mkdirSync(directory, { recursive: true });
  const filePath = path.join(directory, "proxy.ndjson");
  let stream;
  let writtenBytes = 0;

  function openStream() {
    try { writtenBytes = fs.statSync(filePath).size; } catch { writtenBytes = 0; }
    stream = fs.createWriteStream(filePath, { flags: "a" });
    stream.on("error", () => {});
  }

  function rotate() {
    stream.end();
    try {
      fs.rmSync(rotatedPath(filePath, maxRotatedFiles), { force: true });
      for (let i = maxRotatedFiles - 1; i >= 1; i -= 1) {
        const from = rotatedPath(filePath, i);
        if (fs.existsSync(from)) fs.renameSync(from, rotatedPath(filePath, i + 1));
      }
      if (fs.existsSync(filePath)) fs.renameSync(filePath, rotatedPath(filePath, 1));
    } catch {}
    openStream();
  }

  openStream();
  const log = (event, fields = {}) => {
    if (stream.writableLength > 1_048_576) return;
    const line = JSON.stringify({ utc: new Date().toISOString(), event, ...fields }) + "\n";
    const bytes = Buffer.byteLength(line);
    if (writtenBytes > 0 && writtenBytes + bytes > maxFileBytes) rotate();
    stream.write(line);
    writtenBytes += bytes;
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
