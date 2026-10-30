import { randomBytes, scrypt, timingSafeEqual } from "node:crypto";
import { promisify } from "node:util";

const derive = promisify(scrypt);
// OWASP's scrypt fallback: 128 MiB per derivation; the service limits concurrent work.
const options = Object.freeze({ N: 131072, r: 8, p: 1, maxmem: 256 * 1024 * 1024 });
const dummySalt = randomBytes(16);

export const PASSWORD_LENGTH = Object.freeze({ min: 8, max: 128 });

export function validPassword(password) {
  if (typeof password !== "string" || !password.isWellFormed() || password.includes("\0")) return false;
  const length = [...password].length;
  return length >= PASSWORD_LENGTH.min && length <= PASSWORD_LENGTH.max && Buffer.byteLength(password, "utf8") <= 512;
}

export async function hashPassword(password) {
  const salt = randomBytes(16);
  const hash = await derive(password, salt, 64, options);
  return `scrypt$131072$8$1$${salt.toString("hex")}$${hash.toString("hex")}`;
}

export async function verifyPassword(password, stored) {
  const match = /^scrypt\$131072\$8\$1\$([a-f0-9]{32})\$([a-f0-9]{128})$/u.exec(stored ?? "");
  const salt = match ? Buffer.from(match[1], "hex") : dummySalt;
  const expected = match ? Buffer.from(match[2], "hex") : Buffer.alloc(64);
  const actual = await derive(password, salt, 64, options);
  return timingSafeEqual(actual, expected) && match !== null;
}
