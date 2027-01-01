import { randomUUID } from "node:crypto";
import { PASSWORD_LENGTH, hashPassword, validPassword, verifyPassword } from "./passwords.js";
import { createDiscordOAuth } from "./discord.js";
import { openAccountStore } from "./store.js";
import tickets from "./tickets.cjs";
import { USERNAME_PATTERN, isBlockedUsername } from "./usernames.js";
import buildPolicy from "../build-policy.cjs";
import ubi from "../ubi.cjs";

const GAME_PRESENCE_SECONDS = 90;
/// A chat ban without an end: the last second of the year 9999, which dates can still show.
const CHAT_BAN_FOREVER = 253402300799;

export class AuthError extends Error {
  constructor(status, code, message, retryAfter) {
    super(message);
    this.status = status;
    this.code = code;
    this.retryAfter = retryAfter;
  }
}

function credentials(username, password, registration = false) {
  if (typeof username !== "string" || !USERNAME_PATTERN.test(username) ||
      typeof password !== "string" || !password.isWellFormed() || password.length > 512 || password.includes("\0"))
    throw new AuthError(400, "invalid_credentials_format", "Use a username of 3–24 letters, numbers, dots, hyphens or underscores.");
  if (registration) {
    requireAllowedUsername(username);
    requireValidPassword(password);
  }
}

function requireAllowedUsername(username) {
  if (isBlockedUsername(username))
    throw new AuthError(400, "invalid_username", "This name is not allowed. Please choose another one.");
}

function requireNewUsername(username) {
  if (typeof username !== "string" || !USERNAME_PATTERN.test(username))
    throw new AuthError(400, "invalid_username", "Use a username of 3–24 letters, numbers, dots, hyphens or underscores.");
  requireAllowedUsername(username);
}

function requireValidPassword(password) {
  if (!validPassword(password))
    throw new AuthError(400, "invalid_password", `Use a password of ${PASSWORD_LENGTH.min}–${PASSWORD_LENGTH.max} characters.`);
}

function userInfo(account) {
  return {
    id: account.id,
    username: account.username,
    ...(account.avatar_url ? { avatarUrl: account.avatar_url } : {}),
  };
}

export function createAuthService({ directory, mode = "accounts", allowedBuilds = "all", registrationEnabled = true, ipRateLimit = true, sessionSeconds = 86400,
  discord = null, discordFetch = globalThis.fetch, federationClient = null,
  now = () => Math.floor(Date.now() / 1000), presenceChanged = () => {} }) {
  if (!["open", "accounts", "discord"].includes(mode)) throw new Error("Server mode must be 'open', 'accounts' or 'discord'");
  if (!Number.isSafeInteger(sessionSeconds) || sessionSeconds < 60 || sessionSeconds > 604800)
    throw new Error("Session lifetime must be between 60 seconds and seven days");
  const delegatedDiscord = mode === "discord" && Boolean(federationClient);
  const discordOAuth = mode === "discord" && !delegatedDiscord
    ? createDiscordOAuth({ config: discord ?? {}, AuthError, now, fetchImpl: discordFetch })
    : null;
  const maxUsernameChanges = discordOAuth ? discordOAuth.maxUsernameChanges : Number(discord?.maxUsernameChanges ?? 2);
  const builds = buildPolicy.parseAllowedBuilds(allowedBuilds);
  const store = openAccountStore(directory);
  let issuer;
  let state;
  try {
    issuer = tickets.createTicketIssuer(store.signingKey);
    store.publishPublicKey(issuer.publicPem);
    state = store.configureMode(mode, now());
    store.publishAllowedBuilds(builds);
    store.clearPartyRosters();
  }
  catch (error) { store.close(); throw error; }
  const attempts = new Map();
  const gamePresence = new Map();
  const sessionP2p = new Map();
  const sessionRouting = new Map();
  const sessionBypass = new Map();
  const activeGame = (game, time) => game.until > time && store.findSession(game.sessionId, time);
  let hashing = 0, closed = false, drained, closePromise;

  function throttle(address, username = "") {
    const time = now();
    for (const [key, item] of attempts) if (item.until <= time) attempts.delete(key);
    const keys = [
      ...(ipRateLimit && address ? [[`ip:${address}`, 20]] : []),
      ...(username ? [[`user:${username.toLowerCase()}`, 10]] : []),
    ];
    for (const [key, limit] of keys) {
      const item = attempts.get(key);
      if (item?.count >= limit)
        throw new AuthError(429, "too_many_attempts", "Too many attempts. Please try again later.", Math.max(1, item.until - time));
    }
    for (const [key] of keys) {
      if (!attempts.has(key) && attempts.size >= 4096) attempts.delete(attempts.keys().next().value);
      const item = attempts.get(key) ?? { count: 0, until: time + 600 };
      item.count += 1;
      attempts.set(key, item);
    }
  }

  async function withHashing(action) {
    if (closed) throw new Error("Account service is closed");
    if (hashing >= 2) throw new AuthError(503, "authentication_busy", "The server is busy. Please try again.", 3);
    hashing += 1;
    try { return await action(); }
    finally {
      hashing -= 1;
      if (!hashing) drained?.();
    }
  }

  function authenticated(token, audience = "revival-api") {
    if (closed) throw new Error("Account service is closed");
    const time = now();
    const claims = tickets.verifyTicket(token, issuer.publicKey, audience, time);
    const account = claims ? store.findSession(claims.sid, time) : null;
    if (!account || claims.sub !== account.id || claims.iat < account.session_created_at ||
        claims.exp > account.session_expires_at || claims.serverId !== state.serverId || claims.mode !== mode ||
        claims.epoch !== state.epoch || store.currentEpoch() !== state.epoch ||
        account.kind !== (mode === "open" ? "open" : "account"))
      throw new AuthError(401, "invalid_session", "Your session has ended. Please sign in again.");
    if (audience === "revival-game" || claims.appBuildId !== undefined) requireBuild(claims.appBuildId);
    return { account, claims };
  }

  function requireBuild(build) {
    if (!buildPolicy.SUPPORTED_BUILDS.includes(build))
      throw new AuthError(400, "unsupported_build", "This game version is not supported.");
    if (!builds.includes(build))
      throw new AuthError(403, "build_not_allowed", `This server does not allow ${build}. Allowed versions: ${builds.join(", ")}.`);
  }

  function requireAccounts() {
    if (mode === "open") throw new AuthError(409, "mode_mismatch", "This server uses free profiles. Connect with a player name.");
    if (mode !== "accounts") throw new AuthError(409, "mode_mismatch", "This server requires Discord sign-in.");
  }

  function requireDiscord() {
    if (mode !== "discord") throw new AuthError(409, "mode_mismatch", "This server does not use Discord sign-in.");
  }

  function usernameChangeInfo(account) {
    const max = maxUsernameChanges;
    const used = account.username_changes ?? 0;
    return { used, max, remaining: Math.max(0, max - used) };
  }

  function startSession(account, discordAccessToken = null, { queueBypass = false, usernameChangesOverride = null } = {}) {
    const time = now();
    const session = store.createSession(account.id, account.password_hash, time, time + sessionSeconds, mode, state.epoch, discordAccessToken);
    if (!session) throw new AuthError(401, "invalid_session", "The server settings changed. Please reconnect.");
    if (queueBypass) sessionBypass.set(session.id, true);
    const accessToken = issuer.issue({ sub: account.id, sid: session.id, iat: time, nbf: time,
      exp: session.expiresAt, serverId: state.serverId, mode, epoch: state.epoch }, "revival-api");
    return { accessToken, tokenType: "Bearer", expiresAt: new Date(session.expiresAt * 1000).toISOString(),
      sessionId: session.id, serverId: state.serverId, mode, user: userInfo(account),
      ...(mode === "discord" ? { usernameChanges: usernameChangesOverride ?? usernameChangeInfo(account) } : {}) };
  }

  function finishFederatedSignIn(identity) {
    if (closed) throw new Error("Account service is closed");
    if (store.currentEpoch() !== state.epoch)
      throw new AuthError(409, "server_mode_changed", "The server settings changed. Please reconnect.");
    const user = identity?.user;
    if (!user?.id || !user?.username) {
      throw new AuthError(502, "federation_unavailable", "The main BattleCat server returned an invalid profile.");
    }
    const account = store.upsertFederatedAccount({
      id: user.id.toLowerCase(),
      discordId: identity.discordId ?? null,
      username: user.username,
      avatarUrl: user.avatarUrl ?? null,
      usernameChanges: identity.usernameChanges?.used ?? 0,
      centralBanned: Boolean(identity.banned),
    }, now());
    if (!account || account.central_banned) {
      throw new AuthError(403, "account_unavailable", "This account is banned on the main BattleCat network.");
    }
    if (account.banned) {
      throw new AuthError(403, "account_unavailable", "This account is banned on this server.");
    }
    return startSession(account, null, {
      queueBypass: Boolean(identity.queueBypass),
      usernameChangesOverride: identity.usernameChanges ?? undefined,
    });
  }

  function openProfile(username, address) {
    if (closed) throw new Error("Account service is closed");
    if (mode !== "open") throw new AuthError(403, "authentication_required",
      mode === "discord" ? "This server requires Discord authentication." : "This server requires account authentication.");
    if (address !== undefined) throttle(address);
    if (typeof username !== "string" || !username.isWellFormed())
      throw new AuthError(400, "invalid_username", "Choose a player name.");
    const name = username.normalize("NFC").trim();
    if (!name || /\p{Cc}/u.test(name) || Buffer.byteLength(name, "utf8") > 64)
      throw new AuthError(400, "invalid_username", "Choose a player name of up to 64 UTF-8 bytes without control characters.");
    requireAllowedUsername(name);
    const account = store.openProfile(name, now());
    if (account.banned) throw new AuthError(403, "profile_unavailable", "This profile is unavailable.");
    return account;
  }

  const service = {
    publicKey: issuer.publicPem,
    mode,
    info() {
      const methods = mode === "open" ? ["name"]
        : mode === "discord" ? ["session", "discord"]
        : ["session", "password"];
      return { serverId: state.serverId, allowedBuilds: builds, authentication: { mode, methods,
        registrationEnabled: mode === "accounts" && registrationEnabled } };
    },
    connect(username, address) { return startSession(openProfile(username, address)); },
    async discordStart(address) {
      if (closed) throw new Error("Account service is closed");
      requireDiscord();
      if (address !== undefined) throttle(address);
      if (delegatedDiscord) {
        try { return await federationClient.discordStart(); }
        catch (error) { throw new AuthError(error.status ?? 502, error.code ?? "federation_unavailable", error.message); }
      }
      return discordOAuth.startFlow();
    },
    async discordExchange(code, oauthState, address) {
      if (closed) throw new Error("Account service is closed");
      requireDiscord();
      if (address !== undefined) throttle(address);
      if (delegatedDiscord) {
        let identity;
        try { identity = await federationClient.discordExchange(code, oauthState); }
        catch (error) { throw new AuthError(error.status ?? 401, error.code ?? "discord_auth_failed", error.message); }
        return finishFederatedSignIn(identity);
      }
      const { discordId, username, avatarUrl, accessToken } = await discordOAuth.exchangeCode(code, oauthState);
      if (closed) throw new Error("Account service is closed");
      if (store.currentEpoch() !== state.epoch)
        throw new AuthError(409, "server_mode_changed", "The server settings changed. Please reconnect.");
      const account = store.upsertDiscordAccount(discordId, username, avatarUrl, now());
      if (!account || account.banned || account.central_banned)
        throw new AuthError(403, "account_unavailable", "This account is unavailable.");
      return startSession(account, accessToken);
    },
    async discordSso(handoffCode, address) {
      if (closed) throw new Error("Account service is closed");
      requireDiscord();
      if (!delegatedDiscord) {
        throw new AuthError(404, "sso_not_supported", "This server does not accept BattleCat SSO handoffs.");
      }
      if (address !== undefined) throttle(address);
      let identity;
      try { identity = await federationClient.ssoExchange(handoffCode); }
      catch (error) { throw new AuthError(error.status ?? 401, error.code ?? "invalid_sso_code", error.message); }
      return finishFederatedSignIn(identity);
    },
    /// Central hub helper: completes Discord OAuth on behalf of an authenticated community node.
    async discordExchangeForNode(code, oauthState) {
      if (closed) throw new Error("Account service is closed");
      requireDiscord();
      if (!discordOAuth) throw new AuthError(503, "discord_unavailable", "Central Discord OAuth is not configured.");
      const { discordId, username, avatarUrl, accessToken } = await discordOAuth.exchangeCode(code, oauthState);
      if (closed) throw new Error("Account service is closed");
      const account = store.upsertDiscordAccount(discordId, username, avatarUrl, now());
      if (!account || account.banned || account.central_banned) {
        throw new AuthError(403, "account_unavailable", "This account is banned on the main BattleCat network.");
      }
      const queueBypass = await discordOAuth.hasQueueBypass(accessToken);
      return {
        user: userInfo(account),
        discordId,
        banned: false,
        queueBypass,
        usernameChanges: usernameChangeInfo(account),
      };
    },
    /// Central hub helper: resolves an existing canonical profile for a verified SSO handoff.
    federatedIdentity(profileId, { queueBypass = false } = {}) {
      if (closed) throw new Error("Account service is closed");
      const account = store.findById(String(profileId).toLowerCase());
      if (!account || account.banned || account.central_banned) {
        throw new AuthError(403, "account_unavailable", "This account is banned on the main BattleCat network.");
      }
      return {
        user: userInfo(account),
        discordId: store.getDiscordId(account.id),
        banned: false,
        queueBypass: Boolean(queueBypass),
        usernameChanges: usernameChangeInfo(account),
      };
    },
    /// Central hub helper: updates a Discord player's username on behalf of a community node.
    changeUsernameForNode(profileId, newUsername) {
      if (closed) throw new Error("Account service is closed");
      requireDiscord();
      const account = store.findById(String(profileId).toLowerCase());
      if (!account || account.banned || account.central_banned) {
        throw new AuthError(403, "account_unavailable", "This account is unavailable.");
      }
      requireNewUsername(newUsername);
      if (maxUsernameChanges === 0) {
        throw new AuthError(403, "username_change_limit", "Username changes are disabled on this server.");
      }
      const result = store.changeUsername(account.id, newUsername, maxUsernameChanges);
      if (result.error === "username_unchanged") throw new AuthError(400, "username_unchanged", "That is already your current username.");
      if (result.error === "username_change_limit") throw new AuthError(403, "username_change_limit", "You have reached the maximum number of username changes.");
      if (result.error === "username_unavailable") throw new AuthError(409, "username_unavailable", "That username is unavailable.");
      if (result.error || !result.account) throw new AuthError(403, "account_unavailable", "This account is unavailable.");
      return { user: userInfo(result.account), usernameChanges: usernameChangeInfo(result.account) };
    },
    // Loopback debug setup creates no login session and consumes no public login budget.
    debugProfile(username) { return userInfo(openProfile(username)); },
    async register(username, password, address) {
      requireAccounts();
      throttle(address);
      if (!registrationEnabled) throw new AuthError(403, "registration_disabled", "Registration is closed on this server.");
      credentials(username, password, true);
      return withHashing(async () => {
        const hash = await hashPassword(password);
        if (store.currentEpoch() !== state.epoch)
          throw new AuthError(409, "server_mode_changed", "The server settings changed. Please reconnect.");
        const account = store.createAccount(username, hash, now());
        if (!account) throw new AuthError(409, "username_unavailable", "That username is unavailable.");
        return { user: userInfo(account) };
      });
    },
    async login(username, password, address) {
      requireAccounts();
      credentials(username, password);
      throttle(address, username);
      return withHashing(async () => {
        const account = store.findByName(username);
        const valid = await verifyPassword(password, account?.password_hash);
        if (!valid || !account || account.banned)
          throw new AuthError(401, "invalid_login", "The username or password is incorrect, or this account is unavailable.");
        try { return startSession(account); }
        catch (error) {
          if (error instanceof AuthError && error.status === 401)
            throw new AuthError(401, "invalid_login", "Please sign in again.");
          throw error;
        }
      });
    },
    /// Another player's display name for a signed-in client; Ubisoft Connect resolves players by ID.
    userName(token, userId) {
      authenticated(token);
      const account = store.findById(userId.toLowerCase());
      if (!account) throw new AuthError(404, "user_not_found", "This player does not exist.");
      return { userId: account.id, name: account.username, ...(account.avatar_url ? { avatarUrl: account.avatar_url } : {}) };
    },
    /// The profile picture of the account's sign-in provider, if it has one.
    avatarUrl(userId) { return store.findById(userId)?.avatar_url ?? null; },
    session(token) {
      const { account, claims } = authenticated(token);
      return { user: userInfo(account), sessionId: claims.sid,
        expiresAt: new Date(claims.exp * 1000).toISOString(),
        ...(mode === "discord" ? { usernameChanges: usernameChangeInfo(account) } : {}) };
    },
    async changeUsername(token, newUsername, address) {
      if (closed) throw new Error("Account service is closed");
      requireDiscord();
      const { account, claims } = authenticated(token);
      if (delegatedDiscord) {
        if (address !== undefined) throttle(address, account.id);
        let updated;
        try { updated = await federationClient.changeUsername(account.id, newUsername); }
        catch (error) { throw new AuthError(error.status ?? 400, error.code ?? "username_change_failed", error.message); }
        store.upsertFederatedAccount({
          id: account.id,
          discordId: store.getDiscordId(account.id),
          username: updated.user.username,
          avatarUrl: updated.user.avatarUrl ?? account.avatar_url ?? null,
          usernameChanges: updated.usernameChanges?.used ?? (account.username_changes + 1),
          centralBanned: false,
        }, now());
        return updated;
      }
      if (!store.hasDiscordLink(account.id)) {
        throw new AuthError(403, "discord_role_required", "You don't have access to change your username.");
      }
      if (address !== undefined) throttle(address, account.id);
      requireNewUsername(newUsername);
      if (account.username === newUsername) {
        throw new AuthError(400, "username_unchanged", "That is already your current username.");
      }
      if (discordOAuth.maxUsernameChanges === 0) {
        throw new AuthError(403, "username_change_limit", "Username changes are disabled on this server.");
      }
      if ((account.username_changes ?? 0) >= discordOAuth.maxUsernameChanges) {
        throw new AuthError(403, "username_change_limit", "You have reached the maximum number of username changes.");
      }
      try {
        await discordOAuth.verifyRole(account.session_discord_access_token);
      } catch (error) {
        if (error instanceof AuthError && (error.code === "discord_role_required" || error.code === "discord_guild_required")) {
          store.revokeAll(account.id, now());
        } else if (error instanceof AuthError && error.code === "invalid_session") {
          store.revokeSession(claims.sid, now());
        }
        throw error;
      }
      if (closed) throw new Error("Account service is closed");
      if (store.currentEpoch() !== state.epoch) {
        throw new AuthError(409, "server_mode_changed", "The server settings changed. Please reconnect.");
      }
      const result = store.changeUsername(account.id, newUsername, discordOAuth.maxUsernameChanges);
      if (result.error === "username_unchanged") {
        throw new AuthError(400, "username_unchanged", "That is already your current username.");
      }
      if (result.error === "username_change_limit") {
        throw new AuthError(403, "username_change_limit", "You have reached the maximum number of username changes.");
      }
      if (result.error === "username_unavailable") {
        throw new AuthError(409, "username_unavailable", "That username is unavailable.");
      }
      if (result.error || !result.account) {
        throw new AuthError(403, "account_unavailable", "This account is unavailable.");
      }
      return { user: userInfo(result.account), usernameChanges: usernameChangeInfo(result.account) };
    },
    logout(token, all = false) {
      const { account, claims } = authenticated(token);
      if (all) store.revokeAll(account.id, now()); else store.revokeSession(claims.sid, now());
    },
    async changePassword(token, currentPassword, newPassword, address) {
      requireAccounts();
      const { account, claims } = authenticated(token);
      throttle(address, account.username);
      credentials(account.username, currentPassword);
      requireValidPassword(newPassword);
      return withHashing(async () => {
        if (!await verifyPassword(currentPassword, account.password_hash))
          throw new AuthError(401, "invalid_login", "The current password is incorrect.");
        const hash = await hashPassword(newPassword);
        if (!store.changePassword(account.id, account.password_hash, hash, claims.sid, now()))
          throw new AuthError(401, "invalid_session", "Your session has ended. Please sign in again.");
      });
    },
    issueBootstrapTicket(token, options) {
      return service.issueGameTicket(token, undefined, options);
    },
    setSessionP2p(token, enabled) {
      const { claims } = authenticated(token);
      if (enabled) sessionP2p.set(claims.sid, true);
      else sessionP2p.delete(claims.sid);
    },
    getSessionP2p(token) {
      const { claims } = authenticated(token);
      return sessionP2p.get(claims.sid) === true;
    },
    setSessionRouting(token, routing) {
      const { claims } = authenticated(token);
      if (routing && (routing.region || routing.pings)) sessionRouting.set(claims.sid, routing);
      else sessionRouting.delete(claims.sid);
    },
    getSessionRouting(token) {
      const { claims } = authenticated(token);
      return sessionRouting.get(claims.sid) ?? null;
    },
    async canBypassQueue(token) {
      if (mode !== "discord") return false;
      const { account, claims } = authenticated(token);
      if (delegatedDiscord) return sessionBypass.get(claims.sid) === true;
      if (!discordOAuth) return false;
      return discordOAuth.hasQueueBypass(account.session_discord_access_token);
    },
    setQueueBypassRoleIds(raw) {
      return discordOAuth ? discordOAuth.setQueueBypassRoleIds(raw) : [];
    },
    queueBypassRoleIds() {
      return discordOAuth ? discordOAuth.queueBypassRoleIds : [];
    },
    issueGameTicket(token, appBuildId, { p2p = false, routing = null } = {}) {
      const { account, claims } = authenticated(token);
      if (appBuildId !== undefined) requireBuild(appBuildId);
      const time = now(), expiresAt = Math.min(time + 600, claims.exp);
      const effectiveRouting = routing ?? sessionRouting.get(claims.sid) ?? null;
      const ticket = issuer.issue({ sub: account.id, sid: claims.sid, iat: time, nbf: time, exp: expiresAt,
        serverId: state.serverId, mode, epoch: state.epoch,
        userId: account.id, profileId: account.id, idOnPlatform: account.id, nameOnPlatform: account.username,
        sessionId: claims.sid, appId: ubi.APP_ID, platformType: "uplay", env: "prod", appBuildId,
        ...(p2p ? { p2p: true } : {}),
        ...(effectiveRouting?.region ? { region: effectiveRouting.region } : {}),
        ...(effectiveRouting?.pings ? { pings: effectiveRouting.pings } : {}) }, "revival-upc");
      return { ticket, expiresAt: new Date(expiresAt * 1000).toISOString() };
    },
    verifyGameTicket(ticket) {
      const { account, claims } = authenticated(ticket, "revival-upc");
      return { user: userInfo(account), sessionId: claims.sid, appBuildId: claims.appBuildId };
    },
    gameSession(ticket, appBuildId, create = true) {
      const { account, claims } = authenticated(ticket, create ? "revival-upc" : "revival-game");
      const build = appBuildId || claims.appBuildId;
      if (claims.appBuildId && claims.appBuildId !== build)
        throw new AuthError(400, "unsupported_build", "This game version is not supported.");
      requireBuild(build);
      const time = now();
      // A ticket with only minutes left keeps the client at 100% loading: it signs in to the proxy again and again.
      if (create) store.extendSession(claims.sid, time, time + sessionSeconds);
      const session = store.findSession(claims.sid, time);
      const expiresAt = session.session_expires_at;
      // Each game start opens its own UbiServices session; GET and PUT keep its ID, so the
      // proxy recognizes the game after the hourly refresh of its login tokens.
      const gameSessionId = create ? randomUUID() : claims.gameSessionId;
      if (typeof gameSessionId !== "string")
        throw new AuthError(401, "invalid_session", "Your session has ended. Please sign in again.");
      const gameTicket = issuer.issue({ sub: account.id, sid: claims.sid, iat: time, nbf: time, exp: expiresAt,
        serverId: state.serverId, mode, epoch: state.epoch, userId: account.id, profileId: account.id,
        idOnPlatform: account.id, nameOnPlatform: account.username, sessionId: claims.sid, gameSessionId,
        appId: ubi.APP_ID, spaceId: ubi.SPACE_ID,
        platformType: "uplay", env: "prod", appBuildId: build,
        ...(claims.p2p ? { p2p: true } : {}),
        ...(claims.region ? { region: claims.region } : {}),
        ...(claims.pings ? { pings: claims.pings } : {}) }, "revival-game");
      return { ticket: gameTicket, user: userInfo(account), sessionId: claims.sid, expiresAt };
    },
    /// PUT renews the game ticket and extends the existing session, as a game start does.
    refreshGameSession(ticket, appBuildId) {
      const { claims } = authenticated(ticket, "revival-game");
      const time = now();
      store.extendSession(claims.sid, time, time + sessionSeconds);
      return service.gameSession(ticket, appBuildId, false);
    },
    gameIdentity(ticket) {
      const { account, claims } = authenticated(ticket, "revival-game");
      return { userId: account.id, name: account.username, sessionId: claims.sid, appBuildId: claims.appBuildId };
    },
    /// Internal game-server checks use the session verified by the proxy at admission.
    checkGameSession(sessionId, profileId, appBuildId) {
      requireBuild(appBuildId);
      const time = now();
      const account = store.findSession(sessionId, time);
      if (!account || account.id !== profileId || account.kind !== (mode === "open" ? "open" : "account"))
        throw new AuthError(401, "invalid_session", "Your session has ended. Please sign in again.");
      let games = gamePresence.get(profileId);
      if (!games) gamePresence.set(profileId, games = new Map());
      const appeared = games.size === 0;
      const previous = games.get(appBuildId);
      const startedAt = previous?.sessionId === sessionId && previous.until > time ? previous.startedAt : time;
      games.set(appBuildId, { sessionId, startedAt, updatedAt: time, until: time + GAME_PRESENCE_SECONDS });
      if (appeared) presenceChanged(profileId, true, time * 1000);
    },
    isPlaying(profileId, build) {
      const game = gamePresence.get(profileId)?.get(build);
      return !!(game && activeGame(game, now()));
    },
    gameConnections(profileId) {
      const time = now();
      return [...(gamePresence.get(profileId)?.values() ?? [])].filter(game => activeGame(game, time))
        .map(game => ({ applicationId: ubi.APP_ID, stagingSpaceId: ubi.SPACE_ID, connectionProfileId: profileId,
          createdAt: ubi.ubiTime(game.startedAt * 1000), lastModifiedAt: ubi.ubiTime(game.updatedAt * 1000) }));
    },
    pruneGamePresence() {
      const time = now();
      for (const [profileId, games] of gamePresence) {
        for (const [build, game] of games) if (!activeGame(game, time)) games.delete(build);
        if (!games.size) {
          gamePresence.delete(profileId);
          presenceChanged(profileId, false, time * 1000);
        }
      }
    },
    /// Every launcher's status request counts the players, so this reads no sessions from the database;
    /// pruneGamePresence drops the ended ones.
    activeGameProfiles() {
      const time = now();
      const active = new Set();
      for (const [profileId, games] of gamePresence) {
        if ([...games.values()].some(game => game.until > time)) active.add(profileId);
      }
      return active;
    },
    activeBuilds: () => builds,
    searchPlayers: (profileId, query) => store.searchPlayers(profileId, mode === "open" ? "open" : "account", query),
    relationships: store.relationships,
      changeFriendship: (profileId, peerId, action) => store.changeFriendship(profileId, peerId, action, now() * 1000),
    publishPartyRoster: store.publishPartyRoster,
    removePartyRoster: store.removePartyRoster,
    listEntities: (profileId, spaceId) => store.listEntities(profileId, spaceId),
    saveEntity: (entity) => store.saveEntity(entity, now()),
    updateEntity: (id, profileId, changes) => store.updateEntity(id, profileId, changes, now()),
    deleteEntity: (id, profileId) => store.deleteEntity(id, profileId),
    listAccounts: () => store.listAccounts(),
    addPlayerFlags: (accountId, matchId, details) => store.addPlayerFlags(accountId, matchId, now(), JSON.stringify(details)),
    clearPlayerFlags: (accountId, matchId = null) => store.clearPlayerFlags(accountId, matchId),
    clearFlyingOnlyFlags: () => store.clearFlyingOnlyFlags(),
    playerFlags: accountId => store.playerFlags(accountId)
      .map(row => ({ matchId: row.match_id, createdAt: row.created_at, ...JSON.parse(row.details) })),
    findAccount: (id) => store.findById(id),
    inventory: (profileId) => store.inventory(profileId),
    grantItems: (profileId, stores) => store.grantItems(profileId, stores),
    revokeItems: (profileId, stores) => store.revokeItems(profileId, stores),
    rewardsProgress: (profileId) => store.rewardsProgress(profileId),
    saveRewardsProgress: (profileId, entries) => store.saveRewardsProgress(profileId, entries),
    rewardsGranted: (profileId) => store.rewardsGranted(profileId),
    grantRewards: (profileId, grants) => store.grantRewards(profileId, grants),
    restoreRewardsGranted: (profileId, entries) => store.restoreRewardsGranted(profileId, entries),
    deleteRewards: (profileId) => store.deleteRewards(profileId),
    cosmetics: (profileId, build) => store.cosmetics(profileId, build),
    equip: (profileId, build, slot, item) => store.equip(profileId, build, slot, item),
    loadouts: (profileId, build) => store.loadouts(profileId, build),
    selectedLoadout: (profileId, build) => store.selectedLoadout(profileId, build),
    challengeState: (profileId) => store.challengeState(profileId),
    saveChallengeState: (profileId, state) => store.saveChallengeState(profileId, state),
    prestigeState: (profileId) => store.prestigeState(profileId),
    savePrestigeState: (profileId, state) => store.savePrestigeState(profileId, state),
    selectLoadout: (profileId, build, kind, value) => store.selectLoadout(profileId, build, kind, value),
    customPlaylists: (profileId, build) => store.customPlaylists(profileId, build),
    selectPlaylists: (profileId, build, playlists) => store.selectPlaylists(profileId, build, playlists),
    loadoutWeapon: (profileId, build, slot, role, item) => store.loadoutWeapon(profileId, build, slot, role, item),
    saveLoadout: (profileId, build, slot, loadout) => store.saveLoadout(profileId, build, slot, loadout),
    progression: (profileId) => store.progression(profileId),
    saveProgression: (profileId, row) => store.saveProgression(profileId, row),
    weaponProgressions: (profileId) => store.weaponProgressions(profileId),
    saveWeaponProgressions: (profileId, entries) => store.saveWeaponProgressions(profileId, entries),
    playerStats: (profileId) => store.playerStats(profileId),
    savePlayerStats: (profileId, entries) => store.savePlayerStats(profileId, entries),
    lastMatchResult: (profileId) => store.lastMatchResult(profileId),
    saveLastMatchResult: (profileId, resultJson) => store.saveLastMatchResult(profileId, resultJson, now()),
    deleteWeaponProgression: (profileId, weaponUid) => store.deleteWeaponProgression(profileId, weaponUid),
    deletePlayerStats: (profileId) => store.deletePlayerStats(profileId),
    deleteLastMatchResult: (profileId) => store.deleteLastMatchResult(profileId),
    deleteProgression: (profileId) => store.deleteProgression(profileId),
    boosters: (profileId) => store.boosters(profileId),
    spentBoosterStock: (profileId) => store.spentBoosterStock(profileId),
    activateBooster: (...args) => store.activateBooster(...args),
    useBoosters: (...args) => store.useBoosters(...args),
    resetPlayer: (profileId) => store.resetPlayer(profileId),
    deleteAccount: (accountId) => store.deleteAccount(accountId),
    setAccountBanned(accountId, banned) {
      if (typeof banned !== "boolean") throw new TypeError("The ban value must be a boolean");
      return store.setBanned(accountId, banned, now());
    },
    /// Bans an account from chat for `hours`, or until lifted for 0.
    chatBan(accountId, hours) {
      const until = hours === 0 ? CHAT_BAN_FOREVER : now() + hours * 3600;
      store.setChatBannedUntil(accountId, until);
      return until;
    },
    chatUnban: (accountId) => store.setChatBannedUntil(accountId, 0),
    now,
    listBannedProfiles: () => store.listBannedProfiles(),
    syncCentralBans: (bannedProfileIds) => store.syncCentralBans(bannedProfileIds, now()),
    hasAttachmentsUnlocked: (accountId) => store.findById(accountId)?.attachments_unlocked === 1,
    setAttachmentsUnlocked(accountId, unlocked) {
      if (typeof unlocked !== "boolean") throw new TypeError("The attachments unlock value must be a boolean");
      return store.setAttachmentsUnlocked(accountId, unlocked);
    },
    close() {
      closePromise ??= (async () => {
        closed = true;
        if (hashing) await new Promise(resolve => { drained = resolve; });
        store.close();
      })();
      return closePromise;
    },
  };
  return Object.freeze(service);
}
