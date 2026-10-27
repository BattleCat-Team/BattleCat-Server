const { createPrivateKey, createPublicKey, sign, verify } = require("node:crypto");

// Persisted ticket identifiers stay stable across branding changes.
const ISSUER = "xdefiant-revival";
const types = Object.freeze({ "revival-api": "xdr-session+jwt", "revival-upc": "xdr-upc+jwt", "revival-game": "xdr-game+jwt" });
const uuid = /^[a-f0-9]{8}(?:-[a-f0-9]{4}){3}-[a-f0-9]{12}$/u;

function encode(value) {
  return Buffer.from(JSON.stringify(value), "utf8").toString("base64url");
}

function decode(segment) {
  if (!/^[A-Za-z0-9_-]+$/u.test(segment)) throw new Error("Invalid ticket");
  const bytes = Buffer.from(segment, "base64url");
  if (bytes.toString("base64url") !== segment) throw new Error("Invalid ticket");
  return bytes;
}

function createTicketIssuer(pem) {
  const privateKey = createPrivateKey(pem);
  if (privateKey.asymmetricKeyType !== "rsa" || privateKey.asymmetricKeyDetails.modulusLength < 2048)
    throw new Error("An RSA signing key of at least 2048 bits is required");
  const publicKey = createPublicKey(privateKey);
  return Object.freeze({
    publicKey,
    publicPem: publicKey.export({ type: "spki", format: "pem" }),
    issue(claims, audience) {
      if (!Object.hasOwn(types, audience)) throw new Error("Invalid ticket audience");
      const input = `${encode({ alg: "RS256", typ: types[audience] })}.${encode({ ...claims, iss: ISSUER, aud: audience })}`;
      return `${input}.${sign("RSA-SHA256", Buffer.from(input), privateKey).toString("base64url")}`;
    },
  });
}

function verifyTicket(ticket, publicKey, audience, now = Math.floor(Date.now() / 1000)) {
  try {
    if (!Object.hasOwn(types, audience) || typeof ticket !== "string" || ticket.length > 4096) return null;
    const parts = ticket.split(".");
    if (parts.length !== 3) return null;
    const header = JSON.parse(decode(parts[0]).toString("utf8"));
    if (!header || header.alg !== "RS256" || header.typ !== types[audience] ||
        Object.keys(header).some(key => !["alg", "typ"].includes(key))) return null;
    const signature = decode(parts[2]);
    if (!verify("RSA-SHA256", Buffer.from(`${parts[0]}.${parts[1]}`), publicKey, signature)) return null;
    const claims = JSON.parse(decode(parts[1]).toString("utf8"));
    if (!claims || claims.iss !== ISSUER || claims.aud !== audience ||
        typeof claims.sub !== "string" || !uuid.test(claims.sub) ||
        typeof claims.sid !== "string" || !uuid.test(claims.sid) ||
        !Number.isSafeInteger(claims.iat) || !Number.isSafeInteger(claims.nbf) ||
        !Number.isSafeInteger(claims.exp) || claims.iat > now || claims.nbf > now ||
        claims.exp <= now || claims.iat !== claims.nbf || claims.exp <= claims.iat) return null;
    return claims;
  } catch { return null; }
}

module.exports = { createTicketIssuer, verifyTicket };
