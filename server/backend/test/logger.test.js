import assert from "node:assert/strict";
import { Writable } from "node:stream";
import { test } from "node:test";
import { createLogger } from "../src/logger.js";

test("a blocked log sink cannot retain an unbounded request log queue", async () => {
  let blockedWrite;
  const sink = new Writable({ highWaterMark: 16,
    write(_chunk, _encoding, done) { blockedWrite = done; } });
  const logger = createLogger({ fileStream: sink, consoleOutput: false, maxBufferBytes: 64 * 1024 });
  for (let i = 0; i < 5000; i++) logger.info("load", { text: "x".repeat(1000) });
  assert.ok(sink.writableLength <= 64 * 1024);
  assert.ok(logger.stats().droppedFileLines > 4900);
  sink._write = (_chunk, _encoding, done) => done();
  blockedWrite();
  await logger.close();
});

test("log sink errors are observed without an uncaught stream error", async () => {
  const sink = new Writable({ write(_chunk, _encoding, done) { done(new Error("test disk failure")); } });
  const logger = createLogger({ fileStream: sink, consoleOutput: false });
  logger.info("first");
  await new Promise((resolve) => setImmediate(resolve));
  logger.info("after-error");
  assert.equal(logger.stats().fileError, "test disk failure");
  assert.equal(logger.stats().droppedFileLines, 1);
  await logger.close();
});
