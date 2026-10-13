const fs = require("node:fs");
const path = require("node:path");
const { spawnSync } = require("node:child_process");
const { createHash } = require("node:crypto");

function prepare(directory = __dirname, run = spawnSync) {
  if (Number(process.versions.node.split(".")[0]) < 24)
    throw new Error("Node.js 24 or newer is required.");
  for (const name of ["backend", "proxy"]) {
    const cwd = path.join(directory, name);
    const manifest = path.join(cwd, "package.json");
    const lock = path.join(cwd, "package-lock.json");
    const marker = path.join(cwd, "node_modules", ".revival-dependencies");
    const pkg = JSON.parse(fs.readFileSync(manifest, "utf8"));
    const dependencies = Object.keys({ ...pkg.dependencies, ...pkg.optionalDependencies });
    if (!dependencies.length) continue;
    const fingerprint = () => createHash("sha256")
      .update(fs.readFileSync(manifest))
      .update(fs.existsSync(lock) ? fs.readFileSync(lock) : "")
      .update(`${process.versions.node}:${process.platform}:${process.arch}`).digest("hex");
    // Check required manifests; optional packages can be absent on this OS.
    const missing = () => Object.keys(pkg.dependencies ?? {}).some((dependency) =>
      !fs.existsSync(path.join(cwd, "node_modules", dependency, "package.json")));
    if (!missing() && fs.existsSync(marker) && fs.readFileSync(marker, "utf8") === fingerprint()) continue;
    console.log(`Installing ${name} dependencies...`);
    const args = [fs.existsSync(lock) ? "ci" : "install", "--omit=dev", "--no-audit", "--no-fund"];
    // npm.cmd requires a shell on Windows; keep arguments constant and pass the directory as cwd.
    const result = run("npm", args, { cwd, stdio: "inherit", shell: process.platform === "win32" });
    if (result.error || result.status !== 0)
      throw new Error(`npm failed for ${name}: ${result.error?.message ?? result.status}`);
    if (missing()) throw new Error(`Required ${name} dependencies are still missing after npm install.`);
    fs.mkdirSync(path.dirname(marker), { recursive: true });
    fs.writeFileSync(marker, fingerprint());
  }
}

module.exports = { prepare };
if (require.main === module) {
  try { prepare(process.argv[2] ? path.resolve(process.argv[2]) : __dirname); }
  catch (error) { console.error(error.message); process.exitCode = 1; }
}
