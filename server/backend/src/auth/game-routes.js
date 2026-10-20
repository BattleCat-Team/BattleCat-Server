import { randomBytes } from "node:crypto";
import { AuthError } from "./service.js";
import ubi from "../ubi.cjs";

export function gameToken(headers) {
  const authorization = headers.authorization ?? "";
  const match = /^(?:UplayPc_v1|Ubi_v1)\s+t=([A-Za-z0-9._-]{1,4096})$/iu.exec(authorization);
  if (!match || match[0] !== authorization)
    throw new AuthError(401, "invalid_session", "Connect through the launcher before starting the game.");
  return match[1];
}

export function gameSessionResponse(auth, method, headers, clientIp) {
  if (!["POST", "GET", "PUT", "DELETE"].includes(method))
    return { status: 405, headers: { allow: "POST, GET, PUT, DELETE" }, body: { error: "method_not_allowed" } };
  const token = gameToken(headers);
  if (headers["ubi-appid"] && headers["ubi-appid"] !== ubi.APP_ID)
    throw new AuthError(400, "unsupported_application", "This application is not supported.");
  if (method === "DELETE") {
    // The SDK can close its connection without logging the launcher out.
    auth.gameIdentity(token);
    return { status: 204, body: null };
  }
  const session = method === "PUT" ? auth.refreshGameSession(token, headers["ubi-appbuildid"])
    : auth.gameSession(token, headers["ubi-appbuildid"], method === "POST");
  const timestamp = seconds => ubi.ubiTime(seconds * 1000);
  return { status: 200, headers: { "Ubi-SessionId": session.sessionId, "cache-control": "no-store" }, body: {
    platformType: "uplay", ticket: session.ticket, twoFactorAuthenticationTicket: null,
    profileId: session.user.id, userId: session.user.id, idOnPlatform: session.user.id,
    nameOnPlatform: session.user.username, environment: "Prod", expiration: timestamp(session.expiresAt),
    spaceId: ubi.SPACE_ID, clientIp, clientIpCountry: "US",
    serverTime: timestamp(Math.floor(Date.now() / 1000)), sessionId: session.sessionId,
    sessionKey: randomBytes(32).toString("base64"), rememberMeTicket: null,
  } };
}
