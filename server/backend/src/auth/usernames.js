export const USERNAME_PATTERN = /^[A-Za-z0-9][A-Za-z0-9_.-]{2,23}$/u;

// Blocked anywhere in a name.
const SLURS = ["nigga", "nigger", "faggot", "hitler", "siegheil", "heilhitler"];
// Blocked only between separators, because longer harmless names contain them ("Shenanigans", "Ignazio").
const SLUR_WORDS = ["niga", "niger", "neger", "nazi", "kike", "chink", "kanake", "1488"];

const LOOKALIKES = { a: "a4@", e: "e3", g: "g69", h: "h", i: "i1l!|", l: "l1i!|", o: "o0", s: "s5$", t: "t7", z: "z2" };

/// Matches a word with repeated letters, lookalike digits and separators between its letters.
const spelled = (word) => [...word].map((letter) => `[${LOOKALIKES[letter] ?? letter}]+`).join("[\\s_.-]*");

const BLOCKED = new RegExp(
  `${SLURS.map(spelled).join("|")}|(?<![\\p{L}\\p{N}])(?:${SLUR_WORDS.map(spelled).join("|")})(?![\\p{L}\\p{N}])`, "iu");

/// Whether a player name contains a slur or Nazi reference.
export const isBlockedUsername = (name) => BLOCKED.test(name.normalize("NFKD").replace(/\p{Mn}/gu, ""));
