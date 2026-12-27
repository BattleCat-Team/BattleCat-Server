import assert from "node:assert/strict";
import { test } from "node:test";
import { isBlockedUsername } from "../src/auth/usernames.js";

test("slurs are blocked through repeated letters, lookalikes and separators", () => {
  for (const name of ["nigga", "NIGGER", "n1gg3r", "xXNiggaXx", "n_i_g_g_a", "n.i.g.g.e.r", "niiiggggaa", "ni99a", "Nígga",
    "f4ggot", "H1tler", "Hit1er88", "Sieg_Heil", "niga", "the_nazi", "N4zi", "SS-1488"])
    assert.equal(isBlockedUsername(name), true, name);
});

test("harmless names that resemble slurs stay allowed", () => {
  for (const name of ["Shenanigans", "Ignazio", "Nigel", "Nigeria", "Enigma", "Night_Rider", "Snigget", "Raccoon", "Fagott",
    "Hitman", "Hustler", "Nazir", "meow", "Player14880", "Antigua", "BigGame", "Spicy"])
    assert.equal(isBlockedUsername(name), false, name);
});
