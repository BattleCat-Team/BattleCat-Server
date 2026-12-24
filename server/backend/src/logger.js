import fs from "node:fs";
import path from "node:path";

const levels = Object.freeze({ debug: 10, info: 20, warn: 30, error: 40 });
const secretHeaders = new Set([
  "authorization",
  "cookie",
  "proxy-authorization",
  "set-cookie",
  "ubi-appid",
  "ubi-sessionid",
  "ubi-ticket",
]);

export function redactHeaders(headers = {}) {
  return Object.fromEntries(
    Object.entries(headers).map(([key, value]) => [
      key,
      secretHeaders.has(key.toLowerCase()) ? "[REDACTED]" : value,
    ]),
  );
}

const MAX_LOG_BYTES = 50 * 1024 * 1024;
const MAX_ROTATED_FILES = 4;

function rotatedPath(filePath, index) {
  const ext = path.extname(filePath);
  const base = filePath.slice(0, filePath.length - ext.length);
  return `${base}.${index}${ext}`;
}

export function createLogger({ filePath, level = "info", consoleOutput = true,
  fileStream, maxBufferBytes = 1_048_576, maxFileBytes = MAX_LOG_BYTES,
  maxRotatedFiles = MAX_ROTATED_FILES } = {}) {
  const threshold = levels[level] ?? levels.info;
  const managedFile = Boolean(filePath && !fileStream);
  let stream = fileStream;
  let writtenBytes = 0;
  let droppedFileLines = 0, droppedConsoleLines = 0, fileError = null;

  function openStream() {
    fs.mkdirSync(path.dirname(filePath), { recursive: true });
    try { writtenBytes = fs.statSync(filePath).size; } catch { writtenBytes = 0; }
    stream = fs.createWriteStream(filePath, { flags: "a", encoding: "utf8" });
    stream.on("error", (error) => { fileError = error.message; });
  }

  function rotateFile() {
    if (!managedFile || !stream) return;
    const old = stream;
    old.end();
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

  if (managedFile) openStream();
  else stream?.on("error", (error) => { fileError = error.message; });

  function write(logLevel, event, fields = {}) {
    if (levels[logLevel] < threshold) return;
    const entry = JSON.stringify({
      timestamp: new Date().toISOString(),
      level: logLevel,
      event,
      ...fields,
    });
    const line = `${entry}\n`;
    const bytes = Buffer.byteLength(line);
    // Drop logs under backpressure instead of retaining an unbounded queue.
    if (stream) {
      if (managedFile && writtenBytes > 0 && writtenBytes + bytes > maxFileBytes) rotateFile();
      if (!fileError && !stream.destroyed && stream.writableLength + bytes <= maxBufferBytes) {
        stream.write(line);
        writtenBytes += bytes;
      } else droppedFileLines += 1;
    }
    if (consoleOutput) {
      const output = logLevel === "error" ? process.stderr : process.stdout;
      if (output.writableLength + bytes <= maxBufferBytes) output.write(line);
      else droppedConsoleLines += 1;
    }
  }

  return Object.freeze({
    debug: (event, fields) => write("debug", event, fields),
    info: (event, fields) => write("info", event, fields),
    warn: (event, fields) => write("warn", event, fields),
    error: (event, fields) => write("error", event, fields),
    stats: () => ({ droppedFileLines, droppedConsoleLines, fileError }),
    close: () => new Promise((resolve) =>
      (stream && !stream.destroyed ? stream.end(resolve) : resolve())),
  });
}
