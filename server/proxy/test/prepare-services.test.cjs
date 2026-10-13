const { test } = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const { prepare } = require("../../prepare-services.cjs");

function fixture(t, dependencies = {}) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "revival & services "));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  for (const name of ["backend", "proxy"]) {
    fs.mkdirSync(path.join(root, name));
    fs.writeFileSync(path.join(root, name, "package.json"), JSON.stringify({ dependencies }));
  }
  return root;
}

test("built-in-only services need no npm install", (t) => {
  const root = fixture(t);
  prepare(root, () => assert.fail("npm must not run"));
});

test("install missing packages, skip unchanged packages, reinstall changed manifest", (t) => {
  const root = fixture(t, { "revival-test-dependency": "1.0.0" });
  let installs = 0;
  function npm(command, args, options) {
    installs++;
    assert.equal(command, "npm");
    assert.ok(args.includes("--omit=dev"));
    const module = path.join(options.cwd, "node_modules/revival-test-dependency");
    fs.mkdirSync(module, { recursive: true });
    fs.writeFileSync(path.join(module, "index.js"), "module.exports = {};");
    fs.writeFileSync(path.join(module, "package.json"), '{"version":"1.0.0"}');
    fs.writeFileSync(path.join(options.cwd, "package-lock.json"), "{}");
    return { status: 0 };
  }
  prepare(root, npm);
  assert.equal(installs, 2);
  prepare(root, npm);
  assert.equal(installs, 2);
  fs.writeFileSync(path.join(root, "backend/package.json"), JSON.stringify({ dependencies: { "revival-test-dependency": "2.0.0" } }));
  prepare(root, npm);
  assert.equal(installs, 3);
  fs.unlinkSync(path.join(root, "proxy/node_modules/revival-test-dependency/package.json"));
  prepare(root, npm);
  assert.equal(installs, 4);
});

test("an unavailable optional package does not reinstall on every start", (t) => {
  const root = fixture(t);
  fs.writeFileSync(path.join(root, "backend/package.json"), JSON.stringify({ optionalDependencies: { "os-specific-package": "1.0.0" } }));
  let installs = 0;
  const npm = () => { installs++; return { status: 0 }; };
  prepare(root, npm);
  prepare(root, npm);
  assert.equal(installs, 1);
});

test("a successful npm exit with missing required packages still fails", (t) => {
  const root = fixture(t, { "revival-test-dependency": "1.0.0" });
  assert.throws(() => prepare(root, () => ({ status: 0 })), /still missing/);
  assert.equal(fs.existsSync(path.join(root, "backend/node_modules/.revival-dependencies")), false);
});

test("npm failure stops preparation and does not mark dependencies installed", (t) => {
  const root = fixture(t, { "revival-test-dependency": "1.0.0" });
  assert.throws(() => prepare(root, () => ({ status: 1 })), /npm failed/);
  assert.equal(fs.existsSync(path.join(root, "backend/node_modules/.revival-dependencies")), false);
});
