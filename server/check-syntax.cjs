"use strict";
// Syntax-checks every JavaScript file below the given paths (the Visual Studio build step).
// Usage: node check-syntax.cjs <file or directory> ...
const fs = require("node:fs");
const path = require("node:path");
const { spawnSync } = require("node:child_process");

function* scripts(target) {
  if (fs.statSync(target).isFile()) {
    yield target;
    return;
  }
  for (const entry of fs.readdirSync(target, { withFileTypes: true })) {
    if (entry.name === "node_modules") continue;
    const child = path.join(target, entry.name);
    if (entry.isDirectory()) yield* scripts(child);
    else if (/\.(?:c|m)?js$/u.test(entry.name)) yield child;
  }
}

let failed = 0;
for (const target of process.argv.slice(2)) {
  for (const file of scripts(path.resolve(target))) {
    const result = spawnSync(process.execPath, ["--check", file], { stdio: "inherit" });
    if (result.status !== 0) failed += 1;
  }
}
if (failed) {
  console.error(`${failed} file(s) failed the syntax check`);
  process.exitCode = 1;
}
