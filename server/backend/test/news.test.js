import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { test } from "node:test";
import { createNewsService } from "../src/news.js";
import { close, createBackendServer, listen } from "../src/server.js";

function fixture(t) {
  const directory = fs.mkdtempSync(path.join(os.tmpdir(), "revival-news-"));
  t.after(() => fs.rmSync(directory, { recursive: true, force: true }));
  const file = path.join(directory, "news.json");
  const image = fs.readFileSync(new URL("../assets/news/news-background.png", import.meta.url));
  fs.writeFileSync(path.join(directory, "welcome.png"), image);
  const messages = [];
  const logger = Object.fromEntries(["info", "warn", "error"].map(level => [level, (event, fields) => messages.push({ event, ...fields })]));
  const config = { newsFile: file, newsAssetsDirectory: directory, useTls: false,
    host: "127.0.0.1", port: 0, maxBodyBytes: 8192, discoveryMode: false, unlocks: [] };
  const active = { id: "1", title: "Community update", body: "Hello players.", image: "welcome.png",
    publishedAt: "2020-01-01T00:00:00Z", expiresAt: "2099-01-01T00:00:00Z", placements: ["Main menu"] };
  const write = news => fs.writeFileSync(file, JSON.stringify({ news }));
  write([active]);
  return { config, logger, messages, active, write, image, service: createNewsService(config, logger) };
}

test("news has the native SDK contract, correct locale and active menu placement", t => {
  const f = fixture(t);
  f.write([f.active, { ...f.active, id: "2", enabled: false },
    { ...f.active, id: "3", expiresAt: "2021-01-01T00:00:00Z" },
    { ...f.active, id: "4", publishedAt: "2090-01-01T00:00:00Z" }]);
  const result = f.service.match("GET", new URL("https://local/v1/news"), { "ubi-localecode": "de-DE" });
  assert.equal(result.body.news.length, 1);
  const item = result.body.news[0];
  assert.equal(item.type, "NewsFeed");
  assert.equal(item.placement, "Main menu");
  assert.equal(item.locale, "de-DE");
  assert.match(item.publicationDate, /\.\d{7}Z$/u);
  assert.match(item.expirationDate, /\.\d{7}Z$/u);
  assert.equal(item.title, f.active.title);
  assert.deepEqual(item.links, []);
  assert.deepEqual(f.service.match("GET", new URL("https://local/v1/news?spaceId=other"), {}).body.news, []);
});

test("news text and image follow the client's language with an English fallback", t => {
  const f = fixture(t), url = new URL("https://local/v1/news");
  f.write([{ ...f.active, title: { en: "Update", de: "Neuigkeiten", "pt-BR": "Novidades" },
    body: { en: "Hello.", de: "Hallo." }, image: { en: "welcome.png", de: "welcome-de.png" } }]);
  const read = locale => f.service.match("GET", url, { "ubi-localecode": locale }).body.news[0];
  assert.deepEqual([read("de-DE").title, read("de-DE").body, read("de-DE").mediaURL.split("/").pop()],
    ["Neuigkeiten", "Hallo.", "welcome-de.png"]);
  assert.equal(read("pt-BR").title, "Novidades");
  assert.deepEqual([read("fr-FR").title, read("fr-FR").body, read("fr-FR").mediaURL.split("/").pop()],
    ["Update", "Hello.", "welcome.png"]);
  for (const title of [{ de: "Ohne Englisch" }, { en: "Bad key", german: "x" }, { en: "" }]) {
    f.write([{ ...f.active, title }]);
    assert.equal(read("de-DE").title, "Neuigkeiten", "an invalid localized entry keeps the last valid feed");
  }
  assert.equal(f.messages.length, 1, "the same error is logged once");
});

test("each placement is its own news item with a stable ID", t => {
  const f = fixture(t);
  f.write([{ ...f.active, id: "7", placements: ["Popup", "Main menu"] }]);
  const news = f.service.match("GET", new URL("https://local/v1/news"), {}).body.news;
  assert.deepEqual(news.map(item => [item.placement, item.newsId]), [["Popup", "71"], ["Main menu", "70"]]);
  for (const placements of [[], ["Lobby"], ["Popup", "Popup"], undefined]) {
    f.write([{ ...f.active, placements }]);
    assert.equal(f.service.match("GET", new URL("https://local/v1/news"), {}).body.news[0].placement, "Popup");
  }
  assert.equal(f.messages.length, 1, "a repeated error is logged once");
});

test("news edits take effect immediately and invalid edits retain the last valid feed", t => {
  const f = fixture(t), url = new URL("https://local/v1/news");
  assert.equal(f.service.match("GET", url, {}).body.news[0].title, f.active.title);
  f.write([{ ...f.active, title: "Updated news" }]);
  assert.equal(f.service.match("GET", url, {}).body.news[0].title, "Updated news");
  for (const entries of [[{ ...f.active, image: "../private.pem" }], [f.active, f.active],
    [{ ...f.active, expiresAt: "invalid" }]]) {
    f.write(entries);
    assert.equal(f.service.match("GET", url, {}).body.news[0].title, "Updated news");
  }
  assert.equal(f.messages.length, 3);
});

test("HTTP feed and local image endpoints work with discovery disabled", async t => {
  const f = fixture(t), server = createBackendServer({ config: f.config, logger: f.logger });
  t.after(() => close(server));
  const address = await listen(server, f.config), origin = `http://127.0.0.1:${address.port}`;
  const feed = await fetch(`${origin}/v1/news`);
  assert.equal(feed.status, 200);
  assert.equal(feed.headers.get("cache-control"), "no-store");
  const item = (await feed.json()).news[0];
  const image = await fetch(origin + new URL(item.mediaURL).pathname);
  assert.equal(image.headers.get("content-type"), "image/png");
  assert.deepEqual(Buffer.from(await image.arrayBuffer()), f.image);
  assert.equal((await fetch(`${origin}/revival/news/media/private.pem`)).status, 404);
  assert.equal((await fetch(`${origin}/revival/news/media/missing.png`)).status, 404);
  const scoped = await fetch(`${origin}/v1/spaces/${item.spaceId}/news`);
  assert.equal((await scoped.json()).news[0].newsId, item.newsId);
});
