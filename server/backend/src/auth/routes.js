import { AuthError } from "./service.js";

export function isAuthPath(pathname) {
  return pathname === "/revival/v1/auth" || pathname.startsWith("/revival/v1/auth/");
}

export function bearer(headers) {
  const match = /^Bearer ([A-Za-z0-9._-]{1,4096})$/u.exec(headers.authorization ?? "");
  if (!match) throw new AuthError(401, "invalid_session", "Please sign in.");
  return match[1];
}

function jsonBody(body, headers, fields, optionalBooleans = [], optionalExtra = []) {
  if (!/^application\/json(?:\s*;.*)?$/iu.test(headers["content-type"] ?? ""))
    throw new AuthError(415, "unsupported_media_type", "Send account requests as JSON.");
  let value;
  try { value = JSON.parse(new TextDecoder("utf-8", { fatal: true }).decode(body)); }
  catch { throw new AuthError(400, "invalid_json", "The request is not valid JSON."); }
  const allowed = new Set([...fields, ...optionalBooleans, ...optionalExtra]);
  if (!value || Array.isArray(value) || typeof value !== "object" ||
      Object.keys(value).some(field => !allowed.has(field)) ||
      fields.some(field => typeof value[field] !== "string") ||
      optionalBooleans.some(field => value[field] !== undefined && typeof value[field] !== "boolean"))
    throw new AuthError(400, "invalid_request", "The request contains missing or unsupported fields.");
  return value;
}

function sanitizeRegionChoice(raw) {
  if (raw === undefined || raw === null) return undefined;
  if (typeof raw !== "string") throw new AuthError(400, "invalid_request", "Invalid region selection.");
  const trimmed = raw.trim();
  if (!trimmed || trimmed.length > 64 || !/^[A-Za-z0-9._ -]+$/u.test(trimmed))
    throw new AuthError(400, "invalid_request", "Invalid region selection.");
  return trimmed;
}

function sanitizePings(raw) {
  if (raw === undefined || raw === null) return undefined;
  if (typeof raw !== "object" || Array.isArray(raw)) throw new AuthError(400, "invalid_request", "Invalid ping map.");
  const entries = Object.entries(raw);
  if (entries.length > 32) throw new AuthError(400, "invalid_request", "Too many ping entries.");
  const out = {};
  for (const [id, ms] of entries) {
    if (!/^[a-z0-9][a-z0-9._-]{0,31}$/iu.test(id) || typeof ms !== "number" || !Number.isFinite(ms) || ms < 0 || ms > 10_000)
      throw new AuthError(400, "invalid_request", "Invalid ping measurement.");
    out[id.toLowerCase()] = Math.round(ms);
  }
  return out;
}

export async function handleAuthRequest({ method, pathname, headers, body, address, auth, queue = null, hosting = null, federationStore = null }) {
  const route = pathname.slice("/revival/v1/auth".length);
  const user = /^\/users\/([0-9A-Fa-f]{8}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{12})$/u.exec(route);
  if (user) {
    if (method !== "GET") return { status: 405, headers: { allow: "GET" }, body: { error: "method_not_allowed" } };
    if (!auth) return { status: 503, body: { error: "authentication_unavailable" } };
    return { status: 200, body: auth.userName(bearer(headers), user[1]) };
  }
  const methods = { "/connect": "POST", "/register": "POST", "/login": "POST", "/session": "GET", "/logout": "POST",
    "/logout-all": "POST", "/password": "PUT", "/username": "PUT", "/ticket": "POST", "/bootstrap-ticket": "POST",
    "/discord/start": "POST", "/discord/exchange": "POST", "/discord/sso": "POST", "/federation-handoff": "POST" };
  if (!Object.hasOwn(methods, route)) return { status: 404, body: { error: "route_not_found" } };
  if (methods[route] !== method) return { status: 405, headers: { allow: methods[route] }, body: { error: "method_not_allowed" } };
  if (!auth) return { status: 503, body: { error: "authentication_unavailable" } };
  if (route === "/connect") {
    const { username } = jsonBody(body, headers, ["username"]);
    return { status: 200, body: auth.connect(username, address) };
  }
  if (route === "/discord/start") {
    jsonBody(body, headers, []);
    return { status: 200, body: await auth.discordStart(address) };
  }
  if (route === "/discord/exchange") {
    const { code, state } = jsonBody(body, headers, ["code", "state"]);
    return { status: 200, body: await auth.discordExchange(code, state, address) };
  }
  if (route === "/discord/sso") {
    const { handoffCode } = jsonBody(body, headers, ["handoffCode"]);
    return { status: 200, body: await auth.discordSso(handoffCode, address) };
  }
  if (route === "/register" || route === "/login") {
    const { username, password } = jsonBody(body, headers, ["username", "password"]);
    const result = await auth[route.slice(1)](username, password, address);
    return { status: route === "/register" ? 201 : 200, body: result };
  }
  const token = bearer(headers);
  async function enforceQueue(wantsP2p = false) {
    if (!queue || queue.limit < 0) return;
    // Maintenance mode (MaxPlayers = 0) locks everyone except staff bypass, even for P2P.
    // Otherwise P2P players skip the Dedicated queue and do not consume a Dedicated slot.
    const skipDedicatedQueue = wantsP2p && queue.limit > 0 && (!hosting || hosting.p2p);
    if (skipDedicatedQueue) return;
    const session = auth.session(token);
    let check = queue.admit(session.user.id);
    if (!check.allowed && await auth.canBypassQueue?.(token)) {
      check = queue.admit(session.user.id, { bypass: true });
    }
    if (!check.allowed) {
      const message = check.maxPlayers === 0
        ? "The server is currently in maintenance mode. Please wait in the queue."
        : `The server is full (${check.active}/${check.maxPlayers}). Please wait in the queue.`;
      throw new AuthError(503, "server_full", message, 3);
    }
  }
  if (route === "/bootstrap-ticket") {
    const payload = jsonBody(body, headers, [], ["p2p"], ["region", "pings"]);
    const isLauncher = String(headers["user-agent"] ?? "").startsWith("BattleCatLauncher/");
    let wantsP2p;
    if (payload.p2p !== undefined) {
      wantsP2p = payload.p2p;
      auth.setSessionP2p?.(token, wantsP2p);
    } else if (isLauncher) {
      wantsP2p = false;
      auth.setSessionP2p?.(token, false);
    } else {
      // uplay_r264.dll refreshes bootstrap-ticket with {} on game start; inherit the launcher's chosen mode.
      wantsP2p = Boolean(auth.getSessionP2p?.(token));
    }
    const region = sanitizeRegionChoice(payload.region);
    const pings = sanitizePings(payload.pings);
    if (region !== undefined || pings !== undefined) {
      auth.setSessionRouting?.(token, { region, pings });
    } else if (isLauncher) {
      auth.setSessionRouting?.(token, null);
    }
    if (wantsP2p && hosting && !hosting.p2p) {
      throw new AuthError(409, "p2p_disabled", "Peer-to-peer mode is currently disabled on this server.");
    }
    await enforceQueue(wantsP2p);
    const routing = auth.getSessionRouting?.(token) ?? null;
    return { status: 200, body: auth.issueBootstrapTicket(token, { p2p: wantsP2p, routing }) };
  }
  if (route === "/session") return { status: 200, body: auth.session(token) };
  if (route === "/federation-handoff") {
    jsonBody(body, headers, []);
    if (!federationStore) {
      throw new AuthError(404, "federation_disabled", "This server is not a federation hub.");
    }
    const { user } = auth.session(token);
    const queueBypass = Boolean(await auth.canBypassQueue?.(token));
    const handoff = await federationStore.createSsoHandoff(user.id, { queueBypass });
    return { status: 200, body: handoff };
  }
  if (route === "/logout" || route === "/logout-all") {
    auth.logout(token, route === "/logout-all");
    return { status: 204, body: null };
  }
  if (route === "/password") {
    const { currentPassword, newPassword } = jsonBody(body, headers, ["currentPassword", "newPassword"]);
    await auth.changePassword(token, currentPassword, newPassword, address);
    return { status: 204, body: null };
  }
  if (route === "/username") {
    const { username } = jsonBody(body, headers, ["username"]);
    return { status: 200, body: await auth.changeUsername(token, username, address) };
  }
  const { appBuildId } = jsonBody(body, headers, ["appBuildId"]);
  await enforceQueue(false);
  return { status: 200, body: auth.issueGameTicket(token, appBuildId) };
}
