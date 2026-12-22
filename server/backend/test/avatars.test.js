import test from "node:test";
import assert from "node:assert/strict";
import { createAvatars, providerAvatar } from "../src/avatars.js";

const PNG = Buffer.concat([Buffer.from("89504e470d0a1a0a", "hex"), Buffer.alloc(40, 1)]);
const JPEG = Buffer.concat([Buffer.from("ffd8ffe0", "hex"), Buffer.alloc(40, 2)]);
const DISCORD = "11111111-1111-4111-8111-111111111111", STEAM = "22222222-2222-4222-8222-222222222222", NONE = "33333333-3333-4333-8333-333333333333";
const path = profile => `/${profile}/default_146_146.png`;

test("players get the picture of their sign-in provider, others the placeholder", async () => {
  const urls = { [DISCORD]: "https://cdn.discordapp.com/avatars/1/a.png?size=256", [STEAM]: "https://avatars.steamstatic.com/b_full.jpg" };
  const asked = [];
  const avatar = createAvatars({ avatarUrl: profile => urls[profile], fetchImpl: async url => {
    asked.push(url);
    return new Response(url.includes("steam") ? JPEG : PNG);
  } });
  assert.deepEqual(await avatar(path(DISCORD)), { type: "image/png", body: PNG });
  assert.deepEqual(await avatar(path(STEAM)), { type: "image/jpeg", body: JPEG });
  const placeholder = await avatar(path(NONE));
  assert.equal(placeholder.type, "image/png");
  assert.ok(placeholder.body.length < 100);
  assert.equal(await avatar("/not-a-profile/default_146_146.png"), placeholder);
  await Promise.all([avatar(path(DISCORD)), avatar(path(DISCORD.toUpperCase()))]);
  assert.equal(asked.length, 2, "each picture is fetched once");
  urls[DISCORD] = "https://cdn.discordapp.com/avatars/1/new.png";
  await avatar(path(DISCORD));
  assert.equal(asked.at(-1), urls[DISCORD], "a new picture is not hidden by the old one");
});

test("a failed picture falls back and is tried again later", async () => {
  let time = 0, answers = [new Response("gone", { status: 404 }), new Response("<html>"), new Response(Buffer.alloc(2 ** 20 + 1)), new Response(PNG)];
  const avatar = createAvatars({ avatarUrl: () => "https://cdn.discordapp.com/avatars/1/a.png", now: () => time, fetchImpl: async () => answers.shift() });
  for (let failure = 0; failure < 3; failure += 1) {
    assert.ok((await avatar(path(DISCORD))).body.length < 100);
    assert.equal(answers.length, 3 - failure);
    await avatar(path(DISCORD));
    assert.equal(answers.length, 3 - failure, "not asked again at once");
    time += 5 * 60_000 + 1;
  }
  assert.deepEqual((await avatar(path(DISCORD))).body, PNG);
});

test("only the providers' own hosts are asked", () => {
  for (const url of ["http://cdn.discordapp.com/a.png", "https://cdn.discordapp.com:8443/a.png", "https://user@cdn.discordapp.com/a.png",
    "https://example.com/a.png", "https://127.0.0.1/a.png", "file:///etc/passwd", "", null, undefined])
    assert.equal(providerAvatar(url), null, String(url));
});
