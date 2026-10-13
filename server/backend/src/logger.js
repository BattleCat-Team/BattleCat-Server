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

export function createLogger({ filePath, level = "info", consoleOutput = true,
  fileStream, maxBufferBytes = 1_048_576 } = {}) {
  const threshold = levels[level] ?? levels.info;
  let stream = fileStream;
  let droppedFileLines = 0, droppedConsoleLines = 0, fileError = null;

  if (filePath && !stream) {
    fs.mkdirSync(path.dirname(filePath), { recursive: true });
    stream = fs.createWriteStream(filePath, { flags: "a", encoding: "utf8" });
  }
  stream?.on("error", (error) => { fileError = error.message; });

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
      if (!fileError && !stream.destroyed && stream.writableLength + bytes <= maxBufferBytes)
        stream.write(line);
      else droppedFileLines += 1;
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
