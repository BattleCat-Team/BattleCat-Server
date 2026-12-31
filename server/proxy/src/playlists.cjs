"use strict";
// The proxy owns host playlist policy; native map and mode identities stay in build data.
const fs = require("node:fs");
const { randomBytes, createHash } = require("node:crypto");
const { CATALOGS, MAX_PLAYERS, playableModes } = require("./match-catalog.cjs");

const LIMIT = 64;
const keyPattern = /^[a-z0-9-]{1,32}$/u;
const digest = value => createHash("sha256").update(JSON.stringify(value)).digest("hex").slice(0, 16);

class Playlists {
  constructor(filename, syncedFilename = null) {
    this.filename = filename;
    this.syncedFilename = syncedFilename;
    this.source = this.activeFile();
    this.text = fs.readFileSync(this.source, "utf8");
    this.overrides = this.read(this.text);
    for (const catalog of CATALOGS) this.forBuild(catalog.build);
  }

  activeFile() {
    if (this.syncedFilename && fs.existsSync(this.syncedFilename)) return this.syncedFilename;
    return this.filename;
  }

  isSynced() {
    return Boolean(this.syncedFilename && fs.existsSync(this.syncedFilename));
  }

  read(text) {
    const result = new Map();
    let current;
    for (const raw of text.split(/\r?\n/u)) {
      const line = raw.trim();
      if (line.startsWith("[")) {
        current = undefined;
        const section = /^\[Playlist ([a-z0-9]+)\.([a-z0-9-]+)\]$/iu.exec(line);
        if (section) {
          const id = `${section[1].toLowerCase()}.${section[2].toLowerCase()}`;
          if (result.has(id)) throw Error(`Duplicate playlist section ${id}`);
          current = {};
          result.set(id, current);
        } else if (/^\[playlist\b/iu.test(line)) throw Error(`Invalid playlist section: ${line}`);
      } else if (current && line && !/^[;#]/u.test(line)) {
        const equal = line.indexOf("=");
        const key = line.slice(0, equal).trim().toLowerCase(), value = line.slice(equal + 1).trim();
        if (equal < 1 || Object.hasOwn(current, key)) throw Error(`Invalid or duplicate playlist setting: ${key}`);
        current[key] = value;
      }
    }
    for (const [id, values] of result) {
      const [build, key] = id.split(".");
      if (!CATALOGS.some(c => c.name === build) || !keyPattern.test(key)) throw Error(`Unknown playlist build: ${id}`);
      const allowed = ["id", "name", "enabled", "modes", "maps", "screen", "minimumplayers", "maximumplayers"];
      if (Object.keys(values).some(key => !allowed.includes(key))) throw Error(`Unknown playlist setting in ${id}`);
    }
    return result;
  }

  catalog(build) {
    const catalog = CATALOGS.find(c => c.build === build);
    if (!catalog) throw Error("Unsupported playlist build");
    return catalog;
  }

  reload() {
    const nextSource = this.activeFile();
    const text = fs.readFileSync(nextSource, "utf8");
    if (nextSource === this.source && text === this.text) return;
    const overrides = this.read(text);
    for (const catalog of CATALOGS) this.forBuild(catalog.build, overrides);
    this.source = nextSource;
    this.text = text;
    this.overrides = overrides;
  }

  forBuild(build, overrides) {
    if (overrides === undefined) { this.reload(); overrides = this.overrides; }
    const catalog = this.catalog(build);
    const keys = new Set(catalog.playlists.map(p => p.key));
    for (const id of overrides.keys()) if (id.startsWith(`${catalog.name}.`)) keys.add(id.split(".")[1]);
    if (keys.size > LIMIT) throw Error(`At most ${LIMIT} playlists per build are supported`);
    const result = [...keys].map(key => {
      const preset = catalog.playlists.find(p => p.key === key);
      const stored = overrides.get(`${catalog.name}.${key}`) || {};
      const number = (name, fallback) => {
        const text = stored[name] ?? String(fallback);
        if (!/^\d+$/u.test(text)) throw Error(`${key}: invalid ${name}`);
        return Number(text);
      };
      if (stored.enabled !== undefined && !/^(true|false)$/iu.test(stored.enabled)) throw Error(`${key}: invalid Enabled`);
      const modes = stored.modes === undefined ? preset?.modes : stored.modes.split(",").map(s => s.trim());
      const maps = stored.maps === undefined ? preset?.maps : stored.maps.split(",").map(s => s.trim());
      // A playlist can be queued while one of its map and mode pairs can be played; presets without one start disabled.
      const playable = Array.isArray(modes) && Array.isArray(maps) && maps.some(mapKey => {
        const map = catalog.maps.find(m => m.key === mapKey);
        return map && playableModes(catalog, map).some(mode => modes.includes(mode));
      });
      const list = { key, id: stored.id ?? preset?.id, name: stored.name ?? preset?.name,
        enabled: stored.enabled === undefined ? playable : stored.enabled.toLowerCase() !== "false", playable, modes, maps,
        minimumPlayers: number("minimumplayers", preset?.minimumPlayers), maximumPlayers: number("maximumplayers", preset?.maximumPlayers),
        screen: number("screen", preset?.screen ?? 3), preset: !!preset };
      if (!/^[0-9A-F]{32}$/u.test(list.id ?? "") || /^0+$/u.test(list.id) ||
          typeof list.name !== "string" || !list.name.trim() || Buffer.byteLength(list.name) > 128 || /[\r\n]/u.test(list.name) ||
          !Array.isArray(modes) || !modes.length || new Set(modes).size !== modes.length || modes.some(k => !catalog.modes.some(m => m.key === k)) ||
          !Array.isArray(maps) || !maps.length || new Set(maps).size !== maps.length || maps.some(k => !catalog.maps.some(m => m.key === k)) ||
          list.minimumPlayers < 2 || list.maximumPlayers > (list.screen === 6 ? 6 : MAX_PLAYERS) || list.minimumPlayers > list.maximumPlayers || list.maximumPlayers % 2 ||
          ![3,6,7].includes(list.screen) || (list.screen === 7 && !catalog.features.includes("playHighlightedMode")) ||
          (list.screen === 6 && !catalog.features.includes("playPvE")))
        throw Error(`Invalid playlist ${catalog.name}.${key}`);
      if (modes.some(k => !maps.some(map => catalog.maps.find(m => m.key === map).modes.includes(k))) ||
          maps.some(k => !catalog.maps.find(m => m.key === k).modes.some(mode => modes.includes(mode))))
        throw Error(`${key}: every selected map and mode needs a compatible counterpart`);
      list.label = preset && list.name === preset.name ? preset.label : `${digest([list.id,list.name]).toUpperCase()}5245564956414C32`;
      list.labelVersion = preset && list.name === preset.name ? preset.labelVersion : 1;
      list.revision = digest(list);
      return list;
    });
    if (new Set(result.map(p => p.id)).size !== result.length) throw Error("Duplicate playlist ID");
    return result;
  }

  menu(build) {
    return this.forBuild(build).filter(p => p.enabled && p.playable).map(p => this.definition(build, p));
  }

  definition(build, playlist) {
    const catalog = this.catalog(build);
    return { ...playlist,
      items: playlist.maps.flatMap(key => {
        const map = catalog.maps.find(m => m.key === key);
        // The same pairs, in the same order, as Matchmaking.pool: votes name an item by its index.
        const playable = playableModes(catalog, map);
        return playlist.modes.filter(mode => playable.includes(mode)).map(key => {
          const mode = catalog.modes.find(m => m.key === key);
          return { map: map.id, mode: mode.id, variant: mode.variantType ?? 0, name: map.name };
        });
      }) };
  }

  save(build, input) {
    if (this.isSynced()) throw Error("Playlists are synced from the central server; disable SyncPlaylists to edit locally");
    const catalog = this.catalog(build);
    if (!input || !keyPattern.test(input.key) || typeof input.enabled !== "boolean" ||
        typeof input.name !== "string" || !Array.isArray(input.modes) || !Array.isArray(input.maps)) throw Error("Invalid playlist edit");
    const current = this.forBuild(build).find(p => p.key === input.key);
    if (current ? current.revision !== input.revision : input.revision !== null) throw Error("Playlist changed; reload it before saving");
    const id = current?.id ?? randomBytes(16).toString("hex").toUpperCase();
    const stored = { id, name: input.name.trim(), enabled: String(input.enabled), modes: input.modes.join(","), maps: input.maps.join(","),
      screen: String(input.screen), minimumplayers: String(input.minimumPlayers), maximumplayers: String(input.maximumPlayers) };
    const overrides = new Map(this.overrides);
    overrides.set(`${catalog.name}.${input.key}`, stored);
    const result = this.forBuild(build, overrides).find(p => p.key === input.key);
    const disk = fs.readFileSync(this.filename, "utf8");
    if (disk !== this.text) throw Error("server.ini changed outside the playlist editor; restart the proxy to reload it");
    const newline = disk.includes("\r\n") ? "\r\n" : "\n";
    const header = `[Playlist ${catalog.name}.${input.key}]`;
    let dropping = false;
    const lines = disk.split(/\r?\n/u).filter(line => {
      if (/^\s*\[/u.test(line)) dropping = line.trim().toLowerCase() === header.toLowerCase();
      return !dropping;
    });
    const text = `${lines.join(newline).trimEnd()}${newline}${newline}${header}${newline}${
      Object.entries(stored).map(([key,value]) => `${key}=${value}`).join(newline)}${newline}`;
    const temporary = `${this.filename}.${process.pid}.tmp`;
    try { fs.writeFileSync(temporary, text, { flag: "wx" }); fs.renameSync(temporary, this.filename); }
    finally { if (fs.existsSync(temporary)) fs.unlinkSync(temporary); }
    this.overrides = overrides;
    this.text = text;
    return result;
  }
}

module.exports = { Playlists };
