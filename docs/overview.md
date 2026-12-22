# How BattleCat works

## Components

| Folder | What it is |
| --- | --- |
| `client/launcher` | BattleCatLauncher (Rust, Tauri): server list, sign-in, starts `XDefiant.exe` and injects the client core (`BattleCat.dll`) |
| `client/battlecatv2` | BattleCatV2, the client core shipped as `BattleCat.dll`: routes the game's connections to the chosen server, handles TLS/cert and the native server environment, and re-applies its patches past the integrity checks. MinHook inline hooks over a CRC/VMProtect-aware framework |
| `client/core` | **Deprecated**: the original hardware-breakpoint client core, superseded by `client/battlecatv2`. Kept for reference and A/B comparison; no longer packaged |
| `client/upc` | Replacement for Ubisoft Connect's R2 interface: profile, game tickets, callbacks and local saves |
| `client/debug` | Optional network logging (`BattleCatDebug.dll`) |
| `server/backend` | HTTPS UbiServices endpoints (login, profile, news, store, menu data) and the launcher's sign-in API |
| `server/proxy` | Ubisoft's proxy services: proxy list, channels (group, matchmaking) and match allocation |
| `server/gameserver` | Rust game server speaking the game's QUIC/Keel protocol |
| `server/panel` | Server panel (Rust, egui): starts the services, manages players and matches, edits settings |
| `sdk` | C++ protocol library for the client parts, generated from `data/` |
| `data` | Facts about the game, read by every part |
| `tools/asset-studio` | Archive browser and asset editor ([assets.md](assets.md)) |

## What happens when you play

1. The launcher signs in to the selected server and starts the game suspended. The injected client core (`BattleCat.dll`, built from `client/battlecatv2`) loads first and redirects the game's Ubisoft hostnames and proxy list to that server ([protocol](protocol.md#basics)).
2. The game logs in to the backend over HTTPS and loads its profile, news and playlists.
3. The game connects to the proxy, which hands it a signed ticket for the game server of its build.
4. The game joins the **menu world** on the game server; in XDefiant even the main menu is a game-server world. Practice and matches are new joins into other worlds.

The launcher reads `collisionImprovements` from `/revival/v1/server` each time it starts the game. With this setting enabled, the Season 3 client hooks the character contact callback so friendly players pass through immediately without push delay and enemy players physically collide. Older servers without this field, servers with `CollisionImprovements=false`, and builds without a verified hook site retain retail movement collision.

## The game server

Layers, from bytes to gameplay:

- `wire`: encoding of values, IDs and event frames
- `keel`: QUIC transport and handshake
- `netcode`, `wire/compact`: movement packets for clients that know them
- `session`: one client connection; forwards client events to the player's world
- `game`: worlds, players, input, inventory, abilities and game modes

**Worlds.** Menu, Practice and match worlds each run as an instance: one task that owns its state and members, with a fixed tick. See [multiplayer.md](multiplayer.md).

**Messages.** The client sends input batches (movement records and actions) on streams 2-4; the server sends everything on stream 2. Events refer to GUIDs by their index in a per-connection ID table, so every new GUID is announced before the event that uses it.

**Movement packets.** Streams are ordered, so one lost packet holds up everything after it. Clients that say so in their handshake answer (tag `0x43`, Season 3) can get other players' movement, and send their own, in QUIC datagrams instead. Each packet tells which packets of the other side arrived; movement is written as the difference from the newest record the receiver confirmed, and actions repeat until they are confirmed, so every action reaches the game once and in order. Everything else stays on the streams, with small control messages that keep both in order. The client patch turns the packets back into the game's own messages. `[Network]` in `server.ini` turns the parts on; `netcode/viewer.rs` is the client's side in Rust, and the client's C++ port is checked against traces from the server's tests (`traces` in `netcode/tests.rs`). A change to the format or to `wire/compact/table.bin` needs a new `netcode::VERSION`.

**Players.** Every join needs a signed proxy ticket with the player's profile and name. The backend checks the login session at join and every 30 seconds; logout, bans and expiry end the connection. Inventory, cosmetics and loadouts come from the backend ([store.md](store.md)).

**Limits.** A connection queues at most 32 incoming messages and 8192 outgoing frames; incoming frames are limited to 1 MiB. Malformed frames close the connection.

**Consoles.** Each service has a loopback console with one command per line (`help` lists them; answers are `ok <json>` or `error <message>`). An HTTP request line closes the connection, so a web page cannot run commands through them. The panel and `tools/gs-admin.py` use them.

| Service | Address | Examples |
| --- | --- | --- |
| Proxy | `127.0.0.1:20097` | `matches`, `menu <profile>` |
| Backend | `127.0.0.1:20098` | `loadout`, `ban` |
| Game server | `127.0.0.1:20099` | `status`, `watch`, `team`, `godmode`, `ammo` |

## Supporting several builds

The client numbers its events by registration order and obfuscates their names per build, so numbers shift between builds. Each build has a folder `data/builds/<name>/`:

| File | Contents |
| --- | --- |
| `build.json` | The build profile: app build ID, codec family, port, event and action numbers, layouts, WorldInfo, loadout slots, client addresses for the client core, and the reconstructed per-build values (health, ultimate charge, announcers) |
| `events.tsv`, `event-schemas.txt` | The client's event registry and each event's fields |
| `feature-switches.txt` | Switch names the client knows |
| `combat.json` | Weapon damage, ranges, multipliers and attachments |
| `matchmaking.json` | Modes, maps, playlists and map loading data |
| `store-items.json` | Store items ([store.md](store.md)) |

Encodings whose structure differs branch on the codec family (`Codec::Season2` / `Codec::Season3`). To add a build: create its folder, run `python sdk/generate.py`, and give it a free port in `server.ini`.

## Data and settings

| Kind | Where |
| --- | --- |
| How a build speaks | `data/builds/` |
| Game content shared by all builds | `data/content/` (maps, factions, characters, weapons, abilities, bots) |
| Host settings | `server.ini` in the server folder |

`server/config.cjs` reads `server.ini` and passes the settings to each service. The game server reads `data/` once at startup (`XD_DATA_DIR`) and stops with a clear error if a file is invalid.

**Data packs.** Map collision (`.bccol`) and navigation (`.bcnav`) are baked from each build's game files and stay out of this repository. They are published as releases of the data repository named in `data/data-packs.json`; every file is stored once (`<sha256>.z`) and each build version has a manifest. The panel's Data packs page downloads, verifies and installs them into `data/<kind>/<build>/`. The services start only builds whose installed files match their manifest. `python tools/package_data.py <build folder> <version>` prepares a new pack.

**Logs.** The BattleCat parts inside the game write one file per game start to `<game folder>\logs\game <start time> (<process>).log`; the last 20 are kept. Lines marked `!!` are problems. `BATTLECAT_DEBUG_LOG_DETAILS=1` adds technical lines (marked `.`), such as code addresses and which platform functions the game uses (the launcher only forwards `BATTLECAT_DEBUG_*` switches to the game). The launcher keeps its own `launcher.log` in `%LOCALAPPDATA%\BattleCat`.

## Tests

`tools/test.ps1` runs every suite. Golden files freeze the wire output of the game server, proxy and backend; regenerate them with `XD_UPDATE_GOLDEN=1` only for an intended protocol change.

## Rules for reverse engineering

- Check each new message with the client's original codec (encoder, decoder and `IsValid`) before sending it, and store the bytes as a test fixture.
- Never write game memory. Use read-only inspection and offline execution of copied code.
- Never echo scripts or script arguments chosen by the client; the server builds them.
- A feature is done only after a live test in each supported build.
- Analysis material (dumps, databases, captures) stays in the ignored `build/` folder.
- `XDefiant.exe` is packed; `tools/dump-client.py` writes the running image for analysis.
