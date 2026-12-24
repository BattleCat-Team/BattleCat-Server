import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import https from "node:https";
import http2 from "node:http2";
import { before, test } from "node:test";
import { fileURLToPath } from "node:url";
import { generateKeyPairSync } from "node:crypto";
import { DatabaseSync } from "node:sqlite";
import { createAuthService } from "../src/auth/service.js";
import { hashPassword, validPassword, verifyPassword } from "../src/auth/passwords.js";
import { openAccountStore } from "../src/auth/store.js";
import tickets from "../src/auth/tickets.cjs";
import { loadConfig } from "../src/config.js";
import { createBackendServer, listen, close } from "../src/server.js";
import { redactHeaders } from "../src/logger.js";

const password = "A private test password 42!";
const newPassword = "Another private password 73!";
let passwordHash;
before(async () => { passwordHash = await hashPassword(password); });

function fixture(t, options = {}) {
  const directory = fs.mkdtempSync(path.join(os.tmpdir(), "revival accounts & "));
  let time = 1_800_000_000;
  const store = openAccountStore(directory);
  const alpha = store.createAccount("Alpha", passwordHash, time);
  const beta = store.createAccount("Beta", passwordHash, time);
  const signingKey = store.signingKey;
  store.close();
  let currentOptions = { ...options };
  const create = () => createAuthService({ directory, now: () => time, ...currentOptions });
  let auth = create();
  t.after(async () => { await auth.close(); fs.rmSync(directory, { recursive: true, force: true }); });
  return { directory, alpha, beta, signingKey, get auth() { return auth; },
    advance: seconds => { time += seconds; }, now: () => time,
    async restart(changes = {}) {
      await auth.close(); currentOptions = { ...currentOptions, ...changes }; auth = create();
    } };
}

function denied(action, code = "invalid_session") {
  assert.throws(action, error => error.code === code);
}

test("game-server session checks enforce ownership, expiry, bans, logout and access-mode changes", async t => {
  for (const reason of ["logout", "logout-all", "ban", "delete", "mode", "expiry"]) {
    await t.test(reason, async t => {
      const f = fixture(t, { sessionSeconds: 60 });
      const login = await f.auth.login("Alpha", password, "127.0.0.1");
      const check = () => f.auth.checkGameSession(login.sessionId, login.user.id, "main_1963");
      check();
      denied(() => f.auth.checkGameSession(login.sessionId, f.beta.id, "main_1963"));
      denied(() => f.auth.checkGameSession("missing", login.user.id, "main_1963"));
      denied(() => f.auth.checkGameSession(login.sessionId, login.user.id, "foreign_build"), "unsupported_build");
      if (reason === "logout" || reason === "logout-all") f.auth.logout(login.accessToken, reason === "logout-all");
      else if (reason === "ban") f.auth.setAccountBanned(login.user.id, true);
      else if (reason === "delete") f.auth.deleteAccount(login.user.id);
      else if (reason === "mode") await f.restart({ mode: "open" });
      else f.advance(60);
      denied(check);
    });
  }
});

test("game-server authorization follows session renewal rather than the old proxy token lifetime", async t => {
  const f = fixture(t, { sessionSeconds: 60 });
  const login = await f.auth.login("Alpha", password, "127.0.0.1");
  const game = f.auth.gameSession(f.auth.issueBootstrapTicket(login.accessToken).ticket, "main_1963");
  f.advance(50);
  f.auth.refreshGameSession(game.ticket, "main_1963");
  f.advance(20);
  f.auth.checkGameSession(login.sessionId, login.user.id, "main_1963");
  f.advance(40);
  denied(() => f.auth.checkGameSession(login.sessionId, login.user.id, "main_1963"));
});

test("a game started at the end of a login gets a full session", async t => {
  const f = fixture(t, { sessionSeconds: 3600 });
  const login = await f.auth.login("Alpha", password, "127.0.0.1");
  f.advance(3500);
  const game = f.auth.gameSession(f.auth.issueBootstrapTicket(login.accessToken).ticket, "main_1963");
  assert.equal(game.expiresAt, f.now() + 3600);
  f.advance(3000);
  f.auth.checkGameSession(login.sessionId, login.user.id, "main_1963");
  const read = f.auth.gameSession(game.ticket, "main_1963", false);
  assert.equal(read.expiresAt, f.now() + 600, "reading the session does not extend it");
});

async function rejected(action, code) {
  await assert.rejects(action, error => error.code === code);
}

test("passwords have distinct salts and are verified without storing plaintext", async () => {
  const second = await hashPassword(password);
  assert.notEqual(passwordHash, second);
  assert.match(second, /^scrypt\$131072\$8\$1\$/u);
  assert.equal(second.includes(password), false);
  assert.equal(await verifyPassword(password, second), true);
  assert.equal(await verifyPassword("wrong password", second), false);
  assert.equal(await verifyPassword(password, "malformed stored hash"), false);
  assert.equal(validPassword("x".repeat(7)), false);
  assert.equal(validPassword("x".repeat(8)), true);
  assert.equal(validPassword("x".repeat(129)), false);
  assert.equal(validPassword("\ud800".repeat(8)), false);
  assert.equal(validPassword("猫".repeat(8)), true);
});

test("account IDs, password hashes, signing authority and sessions survive a restart", async t => {
  const f = fixture(t);
  const registered = await f.auth.register("New_Player", password, "register-ip");
  const first = await f.auth.login("new_player", password, "login-ip");
  assert.equal(first.user.id, registered.user.id);
  assert.equal(first.user.username, "New_Player");
  const publicKey = f.auth.publicKey;
  await f.restart();
  assert.equal(f.auth.publicKey, publicKey);
  assert.deepEqual(f.auth.session(first.accessToken).user, first.user);
  const second = await f.auth.login("NEW_PLAYER", password, "second-ip");
  assert.equal(second.user.id, first.user.id);
  assert.notEqual(first.sessionId, second.sessionId);
  const store = openAccountStore(f.directory);
  try {
    const account = store.findByName("new_player");
    assert.match(account.password_hash, /^scrypt\$/u);
    assert.equal(Object.values(account).includes(password), false);
  } finally { store.close(); }
});

test("registration rejects duplicates, weak passwords and identity fields", async t => {
  const f = fixture(t);
  await rejected(f.auth.register("ALPHA", password, "one"), "username_unavailable");
  await rejected(f.auth.register("Valid_Name", "short", "two"), "invalid_password");
  await rejected(f.auth.register("bad name", password, "three"), "invalid_credentials_format");
  const closed = createAuthService({ directory: f.directory, registrationEnabled: false });
  try { await rejected(closed.register("Closed", password, "four"), "registration_disabled"); }
  finally { await closed.close(); }
});

test("wrong passwords, unknown accounts and banned accounts cannot log in", async t => {
  const f = fixture(t);
  await rejected(f.auth.login("Alpha", "not the password", "one"), "invalid_login");
  await rejected(f.auth.login("Unknown", password, "two"), "invalid_login");
  const login = await f.auth.login("Alpha", password, "three");
  f.auth.setAccountBanned(f.alpha.id, true);
  denied(() => f.auth.session(login.accessToken));
  await rejected(f.auth.login("Alpha", password, "four"), "invalid_login");
  f.auth.setAccountBanned(f.alpha.id, false);
  denied(() => f.auth.session(login.accessToken));
  const allowed = await f.auth.login("Alpha", password, "five");
  assert.equal(f.auth.session(allowed.accessToken).user.id, f.alpha.id);
});

test("tickets reject tampering, wrong keys, algorithm changes, future validity and wrong audience", async t => {
  const f = fixture(t);
  const login = await f.auth.login("Alpha", password, "one");
  const [header, payload, signature] = login.accessToken.split(".");
  const data = JSON.parse(Buffer.from(payload, "base64url"));
  const encode = value => Buffer.from(JSON.stringify(value)).toString("base64url");
  const issuer = tickets.createTicketIssuer(f.signingKey);
  const altered = `${header}.${encode({ ...data, sub: f.beta.id })}.${signature}`;
  denied(() => f.auth.session(altered));
  denied(() => f.auth.session(`${encode({ alg: "none", typ: "xdr-session+jwt" })}.${payload}.${signature}`));
  denied(() => f.auth.session(`${header}.${payload}.${signature.slice(0, -4)}AAAA`));
  denied(() => f.auth.session(`${header}=.${payload}.${signature}`));
  denied(() => f.auth.session(issuer.issue({ ...data, iat: f.now() + 60, nbf: f.now() + 60 }, "revival-api")));
  denied(() => f.auth.session(issuer.issue({ ...data, exp: data.exp + 1 }, "revival-api")));
  const foreign = tickets.createTicketIssuer(generateKeyPairSync("rsa", { modulusLength: 2048,
    privateKeyEncoding: { type: "pkcs8", format: "pem" }, publicKeyEncoding: { type: "spki", format: "pem" } }).privateKey);
  denied(() => f.auth.session(foreign.issue(data, "revival-api")));
  for (const build of ["main_1963", "s02_65"]) {
    const game = f.auth.issueGameTicket(login.accessToken, build);
    denied(() => f.auth.session(game.ticket));
    denied(() => f.auth.verifyGameTicket(login.accessToken));
    assert.deepEqual(f.auth.verifyGameTicket(game.ticket), { user: login.user, sessionId: login.sessionId, appBuildId: build });
  }
  denied(() => f.auth.issueGameTicket(login.accessToken, "unknown"), "unsupported_build");
  denied(() => f.auth.session("x".repeat(4097)));
});

test("expiry, logout and logout-all invalidate both API and game tickets, including after restart", async t => {
  const f = fixture(t);
  const one = await f.auth.login("Alpha", password, "one");
  const two = await f.auth.login("Alpha", password, "two");
  const other = await f.auth.login("Beta", password, "three");
  const game = f.auth.issueGameTicket(one.accessToken, "s02_65");
  f.auth.logout(one.accessToken);
  denied(() => f.auth.session(one.accessToken));
  denied(() => f.auth.verifyGameTicket(game.ticket));
  assert.equal(f.auth.session(two.accessToken).user.id, f.alpha.id);
  await f.restart();
  denied(() => f.auth.session(one.accessToken));
  f.auth.logout(two.accessToken, true);
  denied(() => f.auth.session(two.accessToken));
  assert.equal(f.auth.session(other.accessToken).user.id, f.beta.id);
  const three = await f.auth.login("Alpha", password, "four");
  const expiredGame = f.auth.issueGameTicket(three.accessToken, "main_1963");
  f.advance(600);
  denied(() => f.auth.verifyGameTicket(expiredGame.ticket));
  assert.equal(f.auth.session(three.accessToken).user.id, f.alpha.id);
  f.advance(86400 - 600);
  denied(() => f.auth.session(three.accessToken));
});

test("password changes require the current password and revoke existing sessions", async t => {
  const f = fixture(t);
  const one = await f.auth.login("Alpha", password, "one");
  const two = await f.auth.login("Alpha", password, "two");
  await rejected(f.auth.changePassword(one.accessToken, "wrong", newPassword, "three"), "invalid_login");
  assert.equal(f.auth.session(two.accessToken).user.id, f.alpha.id);
  await f.auth.changePassword(one.accessToken, password, newPassword, "four");
  denied(() => f.auth.session(one.accessToken));
  denied(() => f.auth.session(two.accessToken));
  await rejected(f.auth.login("Alpha", password, "five"), "invalid_login");
  assert.equal((await f.auth.login("Alpha", newPassword, "six")).user.id, f.alpha.id);
});

test("a ban or logout during asynchronous password work cannot issue or update credentials", async t => {
  const f = fixture(t);
  const signingIn = f.auth.login("Alpha", password, "one");
  f.auth.setAccountBanned(f.alpha.id, true);
  await rejected(signingIn, "invalid_login");
  f.auth.setAccountBanned(f.alpha.id, false);
  const login = await f.auth.login("Alpha", password, "two");
  const changing = f.auth.changePassword(login.accessToken, password, newPassword, "three");
  f.auth.logout(login.accessToken);
  await rejected(changing, "invalid_session");
  assert.equal((await f.auth.login("Alpha", password, "four")).user.id, f.alpha.id);
});

test("rate limits use both account and actual caller address and bound expensive concurrent work", async t => {
  const f = fixture(t);
  for (let i = 0; i < 10; i++) await rejected(f.auth.login("Unknown", password, `address-${i}`), "invalid_login");
  await rejected(f.auth.login("UNKNOWN", password, "different-address"), "too_many_attempts");
  f.advance(600);
  const one = f.auth.login("Alpha", password, "one");
  const two = f.auth.login("Beta", password, "two");
  await rejected(f.auth.login("Alpha", password, "three"), "authentication_busy");
  await Promise.all([one, two]);
  await rejected(f.auth.login("Unknown", password, "four"), "invalid_login");
});

test("IP rate limits cannot be avoided by switching usernames and expire after their window", async t => {
  const f = fixture(t, { registrationEnabled: false });
  for (let i = 0; i < 20; i++)
    await rejected(f.auth.register(`User${i}`, password, "same-address"), "registration_disabled");
  await rejected(f.auth.register("Other_User", password, "same-address"), "too_many_attempts");
  f.advance(600);
  await rejected(f.auth.register("Other_User", password, "same-address"), "registration_disabled");
});

test("disabling IP rate limits allows shared-IP tunnel clients while keeping per-account limits", async t => {
  const f = fixture(t, { registrationEnabled: false, ipRateLimit: false });
  for (let i = 0; i < 25; i++)
    await rejected(f.auth.register(`User${i}`, password, "10.77.77.1"), "registration_disabled");
  for (let i = 0; i < 10; i++)
    await rejected(f.auth.login("Unknown", password, "10.77.77.1"), "invalid_login");
  await rejected(f.auth.login("unknown", password, "10.77.77.1"), "too_many_attempts");
  // Another player behind the same tunnel IP can still sign in.
  assert.equal((await f.auth.login("Alpha", password, "10.77.77.1")).user.id, f.alpha.id);
});

test("simultaneous registration reserves one account for a case-insensitive username", async t => {
  const f = fixture(t);
  const results = await Promise.allSettled([
    f.auth.register("Concurrent", password, "one"), f.auth.register("CONCURRENT", newPassword, "two"),
  ]);
  assert.equal(results.filter(result => result.status === "fulfilled").length, 1);
  assert.equal(results.find(result => result.status === "rejected").reason.code, "username_unavailable");
});

test("session limits remove the oldest session and shutdown drains pending password work", async t => {
  const f = fixture(t);
  const tokens = [];
  for (let i = 0; i < 6; i++) tokens.push((await f.auth.login("Alpha", password, `address-${i}`)).accessToken);
  denied(() => f.auth.session(tokens[0]));
  for (const token of tokens.slice(1)) assert.equal(f.auth.session(token).user.id, f.alpha.id);
  const pending = f.auth.register("Pending", password, "registration-ip");
  await f.auth.close();
  assert.equal((await pending).user.username, "Pending");
  await f.restart();
  assert.equal((await f.auth.login("Pending", password, "login-ip")).user.username, "Pending");
});

async function httpsFixture(t, options = {}) {
  const f = fixture(t, options);
  const events = [];
  const logger = Object.fromEntries(["info", "warn", "error"].map(level => [level,
    (event, fields) => events.push({ level, event, ...fields })]));
  // A self-signed test certificate, so verification does not depend on the machine's provisioned certs.
  const tlsCert = fileURLToPath(new URL("./tls/localhost.pem", import.meta.url));
  const tlsKey = fileURLToPath(new URL("./tls/localhost-key.pem", import.meta.url));
  const config = loadConfig({ host: "127.0.0.1", port: 0, responseLatencyMs: 0,
    logRequestBodies: true, logResponseBodies: true, authMode: f.auth.mode, useTls: true, tlsCert, tlsKey, ...options.config });
  const server = createBackendServer({ config, logger, auth: f.auth });
  const address = await listen(server, config);
  t.after(() => close(server));
  const ca = fs.readFileSync(tlsCert);
  async function request(route, { method = "GET", body, token, headers = {} } = {}) {
    const text = body === undefined ? undefined : JSON.stringify(body);
    return new Promise((resolve, reject) => {
      const req = https.request({ host: "127.0.0.1", port: address.port,
        path: route.startsWith("/revival/") || /^\/v[123]\//u.test(route) ? route : `/revival/v1/auth${route}`,
        method, ca, rejectUnauthorized: true, agent: false,
        headers: { ...(text ? { "content-type": "application/json", "content-length": Buffer.byteLength(text) } : {}),
          ...(token ? { authorization: `Bearer ${token}` } : {}), ...headers } }, res => {
        const chunks = [];
        res.on("data", chunk => chunks.push(chunk));
        res.on("end", () => {
          const result = Buffer.concat(chunks).toString();
          resolve({ status: res.statusCode, headers: res.headers, body: result ? JSON.parse(result) : null });
        });
        res.on("error", reject);
      });
      req.on("error", reject);
      req.end(text);
    });
  }
  return { ...f, request, events, ca, port: address.port };
}

test("real HTTPS account endpoints enforce authentication, strict input and no credential logging", async t => {
  const f = await httpsFixture(t);
  const unknown = await f.request("/admin/create");
  assert.equal(unknown.status, 404);
  assert.equal((await f.request("/login")).status, 405);
  assert.equal((await f.request("/session")).status, 401);
  assert.equal((await f.request("/register", { method: "POST", body: { username: "Spoof", password, id: f.alpha.id } })).status, 400);
  assert.equal((await f.request("/register", { method: "POST", body: { username: "Html", password }, headers: { "content-type": "text/plain" } })).status, 415);
  assert.equal((await f.request("/login", { method: "POST", body: { username: "Alpha", password: "wrong" } })).status, 401);
  const login = await f.request("/login", { method: "POST", body: { username: "Alpha", password } });
  assert.equal(login.status, 200);
  assert.equal(login.headers["cache-control"], "no-store");
  const token = login.body.accessToken;
  const session = await f.request("/session", { token });
  assert.equal(session.body.user.id, f.alpha.id);
  const other = await f.request(`/users/${f.beta.id.toUpperCase()}`, { token });
  assert.deepEqual([other.status, other.body], [200, { userId: f.beta.id, name: "Beta" }]);
  assert.equal((await f.request(`/users/${f.beta.id}`)).status, 401, "names need a signed-in client");
  assert.equal((await f.request("/users/00000000-0000-0000-0000-000000000000", { token })).status, 404);
  const ticket = await f.request("/ticket", { method: "POST", token, body: { appBuildId: "s02_65" } });
  assert.equal(ticket.status, 200);
  assert.equal((await f.request("/session", { token: ticket.body.ticket })).status, 401);
  assert.equal((await f.request("/logout", { method: "POST", token })).status, 204);
  assert.equal((await f.request("/session", { token })).status, 401);
  const logs = JSON.stringify(f.events);
  for (const secret of [password, token, ticket.body.ticket]) assert.equal(logs.includes(secret), false);
  assert.ok(f.events.some(event => event.event === "account.request_completed"));
  const previous = process.env.LOG_SECRET_HEADERS;
  process.env.LOG_SECRET_HEADERS = "true";
  try { assert.equal(redactHeaders({ authorization: token }).authorization, "[REDACTED]"); }
  finally {
    if (previous === undefined) delete process.env.LOG_SECRET_HEADERS;
    else process.env.LOG_SECRET_HEADERS = previous;
  }
});

test("HTTP/2 authentication drains the request and oversized account bodies are rejected", async t => {
  const f = await httpsFixture(t);
  assert.equal((await f.request("/login", { method: "POST", body: { username: "Alpha", password: "x".repeat(9000) } })).status, 413);
  const client = http2.connect(`https://127.0.0.1:${f.port}`, { ca: f.ca, rejectUnauthorized: true });
  t.after(() => client.destroy());
  const result = await new Promise((resolve, reject) => {
    const req = client.request({ ":method": "POST", ":path": "/revival/v1/auth/login", "content-type": "application/json" });
    let status;
    const chunks = [];
    req.on("response", headers => { status = headers[":status"]; });
    req.on("data", chunk => chunks.push(chunk));
    req.on("error", reject);
    req.on("end", () => resolve({ status, body: JSON.parse(Buffer.concat(chunks)) }));
    req.write('{"username":"Alpha",');
    req.end(`"password":${JSON.stringify(password)}}`);
  });
  assert.equal(result.status, 200);
  assert.equal(result.body.user.id, f.alpha.id);
});

test("HTTPS registration, logout-all and password changes follow the same session rules", async t => {
  const f = await httpsFixture(t);
  const registered = await f.request("/register", { method: "POST", body: { username: "Web_Player", password } });
  assert.equal(registered.status, 201);
  assert.deepEqual(Object.keys(registered.body.user).sort(), ["id", "username"]);
  const signIn = async secret => f.request("/login", { method: "POST", body: { username: "web_player", password: secret } });
  const first = await signIn(password), second = await signIn(password);
  assert.equal(first.status, 200);
  assert.equal(second.status, 200);
  assert.equal((await f.request("/logout-all", { method: "POST", token: first.body.accessToken })).status, 204);
  for (const token of [first.body.accessToken, second.body.accessToken])
    assert.equal((await f.request("/session", { token })).status, 401);
  const third = await signIn(password);
  assert.equal((await f.request("/password", { method: "PUT", token: third.body.accessToken,
    body: { currentPassword: password, newPassword } })).status, 204);
  assert.equal((await f.request("/session", { token: third.body.accessToken })).status, 401);
  assert.equal((await signIn(password)).status, 401);
  const final = await signIn(newPassword);
  assert.equal(final.status, 200);
  assert.equal(final.body.user.id, registered.body.user.id);
  const logs = JSON.stringify(f.events);
  for (const secret of [password, newPassword, final.body.accessToken]) assert.equal(logs.includes(secret), false);
});

test("free profiles need only a name, retain their identity and cannot access protected names", async t => {
  const f = fixture(t, { mode: "open" });
  const protectedName = f.auth.connect("Alpha", "one");
  assert.notEqual(protectedName.user.id, f.alpha.id);
  const guest = f.auth.connect(" A friend 猫 ", "two");
  assert.equal(guest.user.username, "A friend 猫");
  assert.equal(guest.mode, "open");
  assert.equal(f.auth.info().authentication.registrationEnabled, false);
  await f.restart();
  assert.equal(f.auth.session(guest.accessToken).user.id, guest.user.id);
  assert.equal(f.auth.connect("a FRIEND 猫", "three").user.id, guest.user.id);
  for (const name of ["", "   ", "bad\nname", "x".repeat(65), "\ud800"])
    denied(() => f.auth.connect(name, "four"), "invalid_username");
  await rejected(f.auth.login("Alpha", password, "five"), "mode_mismatch");
  await rejected(f.auth.changePassword(guest.accessToken, password, newPassword, "six"), "mode_mismatch");
});

test("switching access modes invalidates old sessions without claiming or deleting profiles", async t => {
  const f = fixture(t, { mode: "open" });
  const guest = f.auth.connect("Guest", "one");
  const ticket = f.auth.issueGameTicket(guest.accessToken, "s02_65");
  const serverId = f.auth.info().serverId;
  await f.restart({ mode: "accounts" });
  assert.equal(f.auth.info().serverId, serverId);
  denied(() => f.auth.session(guest.accessToken));
  denied(() => f.auth.verifyGameTicket(ticket.ticket));
  denied(() => f.auth.connect("Guest", "two"), "authentication_required");
  const created = await f.auth.register("Guest", password, "three");
  assert.notEqual(created.user.id, guest.user.id);
  const account = await f.auth.login("Guest", password, "four");
  assert.equal(account.mode, "accounts");
  await f.restart({ mode: "open" });
  denied(() => f.auth.session(account.accessToken));
  const restored = f.auth.connect("Guest", "five");
  assert.equal(restored.user.id, guest.user.id);
  denied(() => f.auth.session(guest.accessToken));
  await f.restart({ mode: "accounts" });
  denied(() => f.auth.session(restored.accessToken));
  denied(() => f.auth.session(account.accessToken));
  assert.equal((await f.auth.login("Guest", password, "six")).user.id, account.user.id);
});

test("identities and sessions are scoped to the selected backend", async t => {
  const first = fixture(t, { mode: "open" }), second = fixture(t, { mode: "open" });
  const one = first.auth.connect("Guest", "one"), two = second.auth.connect("Guest", "two");
  assert.notEqual(one.serverId, two.serverId);
  assert.notEqual(one.user.id, two.user.id);
  denied(() => second.auth.session(one.accessToken));
  denied(() => first.auth.session(two.accessToken));
});

test("the existing account database migrates without losing account IDs or passwords", async t => {
  const directory = fs.mkdtempSync(path.join(os.tmpdir(), "revival old accounts "));
  let auth;
  t.after(async () => { await auth?.close(); fs.rmSync(directory, { recursive: true, force: true }); });
  const id = "12345678-1234-1234-1234-123456789abc";
  const db = new DatabaseSync(path.join(directory, "accounts.sqlite"));
  db.exec(`CREATE TABLE accounts (id TEXT PRIMARY KEY, username TEXT NOT NULL, username_key TEXT NOT NULL UNIQUE,
    password_hash TEXT NOT NULL, created_at INTEGER NOT NULL, banned INTEGER NOT NULL DEFAULT 0 CHECK(banned IN(0,1))) STRICT;
    CREATE TABLE sessions (id TEXT PRIMARY KEY, user_id TEXT NOT NULL REFERENCES accounts(id),
    created_at INTEGER NOT NULL, expires_at INTEGER NOT NULL, revoked_at INTEGER) STRICT;
    CREATE TABLE settings (name TEXT PRIMARY KEY, value TEXT NOT NULL) STRICT;
    PRAGMA user_version = 1;`);
  db.prepare("INSERT INTO accounts VALUES (?, 'Legacy', 'legacy', ?, 1800000000, 0)").run(id, passwordHash);
  db.close();
  auth = createAuthService({ directory, mode: "accounts" });
  assert.equal((await auth.login("LEGACY", password, "one")).user.id, id);
});

test("backend discovery selects the access mode and protected accounts reach the game with their own session", async t => {
  const open = await httpsFixture(t, { mode: "open", config: { collisionImprovements: true } });
  const info = await open.request("/revival/v1/server");
  assert.equal(info.status, 200);
  assert.equal(info.body.protocol, "xdefiant-revival");
  assert.equal(info.body.collisionImprovements, true);
  assert.deepEqual(info.body.authentication, { mode: "open", methods: ["name"], registrationEnabled: false });
  assert.equal(info.body.discordUrl, undefined);
  assert.equal(info.body.githubUrl, undefined);
  const connected = await open.request("/connect", { method: "POST", body: { username: "Friend" } });
  assert.equal(connected.status, 200);
  assert.equal(connected.body.user.username, "Friend");
  assert.equal(connected.body.serverId, info.body.serverId);
  assert.equal((await open.request("/session", { token: connected.body.accessToken })).status, 200);
  const links = { discordUrl: "https://discord.gg/battlecat", githubUrl: "https://github.com/BattleCat-Team/BattleCat" };
  const accounts = await httpsFixture(t, { mode: "accounts", config: { ...links, collisionImprovements: false } });
  const { discordUrl, githubUrl, collisionImprovements } = (await accounts.request("/revival/v1/server")).body;
  assert.equal(collisionImprovements, false);
  assert.deepEqual({ discordUrl, githubUrl }, links);
  assert.equal((await accounts.request("/connect", { method: "POST", body: { username: "Friend" } })).status, 403);
  assert.equal((await accounts.request("/register", { method: "POST", body: { username: "Protected", password } })).status, 201);
  const signedIn = await accounts.request("/login", { method: "POST", body: { username: "Protected", password } });
  assert.equal(signedIn.status, 200);
  assert.equal((await accounts.request("/v3/profiles/sessions", { method: "POST", body: {} })).status, 401);
  const bootstrap = await accounts.request("/bootstrap-ticket", { method: "POST", token: signedIn.body.accessToken, body: {} });
  const game = await accounts.request("/v3/profiles/sessions", { method: "POST", body: {},
    headers: { authorization: `uplaypc_v1 t=${bootstrap.body.ticket}`, "ubi-appbuildid": "s02_65" } });
  assert.equal(game.status, 200);
  assert.equal(game.body.userId, signedIn.body.user.id);
  assert.equal(game.body.nameOnPlatform, "Protected");
});

test("real HTTPS game login accepts a server-issued bootstrap and never logs session credentials", async t => {
  const f = await httpsFixture(t, { mode: "open" });
  const connected = await f.request("/connect", { method: "POST", body: { username: "NetworkFriend" } });
  const bootstrap = await f.request("/bootstrap-ticket", { method: "POST", token: connected.body.accessToken, body: {} });
  assert.equal(bootstrap.status, 200);
  assert.equal((await f.request("/v3/profiles/sessions", { method: "POST", body: {} })).status, 401);
  const game = await f.request("/v3/profiles/sessions", { method: "POST", body: {},
    headers: { authorization: `uplaypc_v1 t=${bootstrap.body.ticket}`, "ubi-appbuildid": "s02_65" } });
  assert.equal(game.status, 200);
  assert.equal(game.body.userId, connected.body.user.id);
  assert.equal(game.body.sessionId, connected.body.sessionId);
  assert.equal(game.headers["cache-control"], "no-store");
  const user = `/v3/users/${connected.body.user.id}`;
  const identity = await f.request(user, { headers: { authorization: `ubi_v1 t=${game.body.ticket}` } });
  assert.equal(identity.status, 200);
  assert.equal(identity.body.nameOnPlatform, "NetworkFriend");
  assert.equal((await f.request(user, { headers: { authorization: `Ubi_v1 t=${bootstrap.body.ticket}` } })).status, 401);
  const gameHeaders = { authorization: `Ubi_v1 t=${game.body.ticket}` };
  const party = await f.request("/v1/spaces/30101a43-422c-4c6b-ab19-e6ea319a5dfa/parties",
    { method: "POST", headers: gameHeaders, body: {} });
  assert.equal(party.status, 200);
  const grant = await f.request(`/v1/parties/${party.body.partyId}/accessTokens`,
    { method: "POST", headers: gameHeaders, body: {} });
  assert.equal(grant.status, 200);
  await f.request("/logout", { method: "POST", token: connected.body.accessToken });
  assert.equal((await f.request("/v3/profiles/sessions", { headers: { authorization: `Ubi_v1 t=${game.body.ticket}` } })).status, 401);
  const logs = JSON.stringify(f.events);
  for (const secret of [connected.body.accessToken, bootstrap.body.ticket, game.body.ticket, game.body.sessionKey, grant.body.accessToken])
    assert.equal(logs.includes(secret), false);
});
