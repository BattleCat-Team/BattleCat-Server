import { randomBytes } from "node:crypto";
import { AuthError } from "./service.js";

export function gameToken(headers) {
  const authorization = headers.authorization ?? "";
  const match = /^(?:UplayPc_v1|Ubi_v1)\s+t=([A-Za-z0-9._-]{1,4096})$/iu.exec(authorization);
  if (!match || match[0] !== authorization)
    throw new AuthError(401, "invalid_session", "Connect through the launcher before starting the game.");
  return match[1];
}

export function gameSessionResponse(auth, method, headers, clientIp) {
  if (!["POST", "GET", "DELETE"].includes(method))
    return { status: 405, headers: { allow: "POST, GET, DELETE" }, body: { error: "method_not_allowed" } };
  const token = gameToken(headers);
  if (headers["ubi-appid"] && headers["ubi-appid"] !== "66333333-e688-4d1f-b693-39267e890df2")
    throw new AuthError(400, "unsupported_application", "This application is not supported.");
  if (method === "DELETE") {
    // The SDK can close its connection without logging the launcher out.
    auth.gameIdentity(token);
    return { status: 204, body: null };
  }
  const session = auth.gameSession(token, headers["ubi-appbuildid"], method === "POST");
  const timestamp = seconds => new Date(seconds * 1000).toISOString().replace(/\.(\d{3})Z$/u, (_, ms) => `.${ms}0000Z`);
  return { status: 200, headers: { "Ubi-SessionId": session.sessionId, "cache-control": "no-store" }, body: {
    platformType: "uplay", ticket: session.ticket, twoFactorAuthenticationTicket: null,
    profileId: session.user.id, userId: session.user.id, idOnPlatform: session.user.id,
    nameOnPlatform: session.user.username, environment: "Prod", expiration: timestamp(session.expiresAt),
    spaceId: "30101a43-422c-4c6b-ab19-e6ea319a5dfa", clientIp, clientIpCountry: "US",
    serverTime: timestamp(Math.floor(Date.now() / 1000)), sessionId: session.sessionId,
    sessionKey: randomBytes(32).toString("base64"), rememberMeTicket: null,
  } };
}
