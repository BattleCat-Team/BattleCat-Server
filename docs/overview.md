# How XDefiant Revival works

## Components

| Folder | What it is |
| --- | --- |
| `client/launcher` | Signs in at the chosen backend, starts `XDefiant.exe` and injects Trust. |
| `client/trust` | DLL inside the game. Makes the game accept the revival certificate, routes Ubisoft host names to the chosen backend and recovers a stuck world load. Finds the code it needs by pattern scan. |
| `client/upc` | Replacement for Ubisoft Connect (`uplay_r2`), based on Goldberg. |
| `client/recon` | Optional passive network tracer. |
| `server/backend` | HTTPS UbiServices endpoints (login, profile, news, menu data) and the launcher's sign-in API. |
| `server/proxy` | Ubisoft's proxy services: proof-of-work TLS, proxy list and the channel multiplexer (group, matchmaking). Sends a join to the game server of the client's build with a signed ticket. |
| `server/gameserver` | Our Rust game server. Speaks the game's QUIC/Keel protocol. |
| `server/panel` | BattleCat server panel (Rust, egui): starts and stops the services, manages sessions and their players, edits the settings; developer tools (console, event log, packets) under Advanced. |
| `sdk` | C++ protocol library used by the client parts. Its tables are generated from `data/`. |
| `data` | Facts about the game, read by every part (see below). |
| `docs` | This documentation. |

## What happens when you play

1. `run-revival.bat` starts the launcher. It signs in with a free profile and starts the game with Trust and the UPC runtime.
2. The game talks HTTPS to the backend: login, profile, news, playlists.
3. The game connects to the proxy. The proxy picks the game-server listener for the client's build.
4. The game connects to the game server. First it joins the **menu world**. In XDefiant even the main menu is a game-server world. Opening Practice makes a new join into a **Practice world**.

## The game server

Layers, from bytes to gameplay:

- `wire`: encoding of values, IDs and event frames.
- `keel`: QUIC transport and handshake.
- `session`: one client connection, with its streams and its game task.
- `game`: worlds, game modes (Practice so far), input, inventory and abilities. `abilities.rs` and `skills/` work the same in every mode.

**Worlds.** There are three kinds: menu, Practice and match. Today every connection gets its own world, because multiplayer does not exist yet. Two players never see each other.

**Planned matches.** A match will work like a Fortnite server: one match is one world with its players. A match owns players and world state. Each connection keeps only its transport, its build's codec and its ID table. One process can host several matches; that only saves resources. Joins must be assigned by verified party membership, never by a party ID the client claims. Practice gets a host option: private (default, solo or own party) or global (everyone on that host). Season 2 and Season 3 players never share a world until cross-build replication exists.

**Messages.** The client sends input batches on runtime streams 2–4. A batch holds movement records and actions. Batches are retransmitted, so every action is deduplicated by its sequence number. The server acknowledges the newest record and echoes accepted actions. Everything the server sends goes out on stream 2.

**IDs.** Events reference GUIDs by their index in a per-connection ID table. Announce every new GUID before the event that uses it.

**Admin console.** `admin.rs` listens on loopback (`XD_GAMESERVER_ADMIN`, default `127.0.0.1:20099`) for one command per line; `help` lists them and each answer is `ok <json>` or `error <message>`. Session commands take a session ID or `all` and run in that session's game task (`game/admin.rs`), so they use its build and ID table: named events resolve to the build's delimiter and GUID fields are announced first. `watch` streams the event log. The panel and `tools/gs-admin.py` are clients of this console; the panel's buttons send the same commands its Advanced console accepts.

**Player data.** The backend keeps each player's store inventory, equipped cosmetics and custom loadouts ([store.md](store.md)). The game server asks the backend console (`XD_BACKEND_CONSOLE`, loopback) for them at join and saves changes there before it confirms them.

**Players.** The proxy's join tickets (menu and Practice) carry the verified player's profile ID and name under the ticket's HMAC, so sessions show who is connected. Joins without a proxy ticket keep working but stay anonymous.

**Assignments.** Every game start opens its own UbiServices game session (`gameSessionId` in the game ticket); GET and PUT refreshes keep it. The proxy keeps a Practice assignment under that game session for the configured Practice session length. The client logs in to the proxy again with new tokens about once an hour and asks for its play token again; a play token naming another instance makes it leave its world.

## Supporting several builds

The client numbers its events by registration order, and the names are obfuscated per build. When a new event is added, all numbers after it shift. Each build therefore has a folder `data/builds/<name>/`:

- `build.json`: the profile every part reads.
  - app build ID and protocol version
  - `codec`: which codec family it uses
  - `defaultPort`
  - `events`: event numbers
  - `actions`: action-registry indices
  - `layout`: counts that differ
  - `factionMaxHealth`: maximum health of factions whose talent changes it
  - `eventSources`: values of the client's event-source enum (score popup icons)
  - `worldInfo`: the WorldInfo layout
  - `customLoadouts`: slot count and initial equipment
  - `native`: client addresses for Trust
- `store-items.json`: the store items behind cosmetics, characters, factions and weapons ([store.md](store.md)).
- `events.tsv`: the client's complete event registry.
- `event-schemas.txt`: the field layout of each event, extracted from the client's serializers.
- `feature-switches.txt`: the switch names the client knows.
- `combat.json`: reconstructed weapon damage, ranges, body-part multipliers, projectile limits and attachment bonuses; an empty table marks combat values not yet reconstructed for that build.

Encodings whose structure differs (not just a number or a count) branch on the codec family (`Codec::Season2` / `Codec::Season3` in Rust). A new build either names an existing family or needs a new one.

To add a build:

1. Create its folder.
2. Run `python sdk/generate.py`.
3. Add its port to `server.ini` if the default port is taken.

## Data and settings

| Kind | Where | Who edits it |
| --- | --- | --- |
| How a build speaks | `data/builds/` | we (later a finder tool) |
| What exists in the game | `data/content/` | we |
| What the host wants | `server.ini` | the server operator |

`data/content/` holds:

- `maps.json`: map names and the Practice Zone's entry spawn, station volumes, target NPCs, collision boxes and native refill script
- `factions.json`: each faction's abilities and ultimate
- `characters.json`: characters and their default outfits
- `practice-loadouts.json`: the Practice presets
- `weapons/`: ammunition and attachment sockets
- `abilities/` and `gadgets/`: one file per item ([abilities.md](abilities.md))

The game server reads `data/` once at startup (`XD_DATA_DIR`, set by the service launcher) and stops with a clear error if a file is invalid. The package ships the JSON files with the server. Run `python sdk/generate.py` after changing `data/builds/`.

## Tests

`tools/test.ps1` runs every suite. Golden files freeze the wire output of the game server, the proxy and the backend. Regenerate them with `XD_UPDATE_GOLDEN=1` only for an intended protocol change.

## Rules for reverse engineering

- Check each new message with the client's original codec (encoder, decoder and `IsValid`) before sending it. Store the bytes as a test fixture.
- Never write game memory. Use read-only inspection and offline execution of copied code.
- Never echo scripts or script arguments chosen by the client. The server builds them.
- A feature is done only after a live test in each supported build.
- Local analysis material (dumps, analysis databases, captures) stays in the ignored `build/` folder and is not needed to build.
- `XDefiant.exe` is packed; its code exists only in the running process. `tools/dump-client.py` writes that image in mapped layout with the runtime base, as `tools/test.ps1 -ClientDumps` and `tools/find-client-protocol.py --dump` read it.
