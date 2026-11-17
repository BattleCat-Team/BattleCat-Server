# How BattleCat works

## Components

| Folder | What it is |
| --- | --- |
| `client/launcher` | BattleCatLauncher (Rust, Tauri): server list, free profiles and account sign-in, starts `XDefiant.exe` and injects BattleCatCore. |
| `client/core` | BattleCatCore (`BattleCat.dll`): connects the game to the BattleCat services, handles certificates and recovers stuck world loads. |
| `client/upc` | Our R2 ABI adapter: authenticated backend profile and game tickets, installation language, asynchronous callbacks and local profile saves. |
| `client/debug` | ClientDebug (`BattleCatDebug.dll`): optional network logging for debugging. |
| `server/backend` | HTTPS UbiServices endpoints (login, profile, news, menu data) and the launcher's sign-in API. |
| `server/proxy` | Ubisoft's proxy services: proof-of-work TLS, proxy list and the channel multiplexer (group, matchmaking). Sends a join to the game server of the client's build with a signed ticket. |
| `server/gameserver` | Our Rust game server. Speaks the game's QUIC/Keel protocol. |
| `server/panel` | BattleCat server panel (Rust, egui): starts and stops the services, manages sessions and their players, edits the settings; developer tools (console, event log, packets) under Advanced. |
| `sdk` | C++ protocol library used by the client parts. Its tables are generated from `data/`. |
| `data` | Facts about the game, read by every part (see below). |
| `docs` | This documentation. |
| `tools/asset-studio` | C# / WPF archive browser and asset editor; version-38 SDF reading, native data editing through JSON, table and texture views ([asset formats](assets.md)). |

## What happens when you play

1. The launcher connects to the selected server with a free profile or a protected account and starts the game suspended with the session in its environment. BattleCatCore loads first (early-bird APC) and signals when the game may connect. R2 verifies that session directly with the backend and requests its game ticket there; it renews tickets before expiry.
2. The game talks HTTPS to the backend: login, profile, news, playlists.
3. The game connects to the proxy. The proxy picks the game-server listener for the client's build.
4. The game connects to the game server. First it joins the **menu world**. In XDefiant even the main menu is a game-server world. Opening Practice makes a new join into a **Practice world**.

The adapter implements the R2 calls used for identity, tickets, callbacks and local
saves. The game imports `upc_r2_loader64.dll`, while UbiServices separately loads
`uplay_r264.dll` by name. Both paths reach one implementation through the loader's
forwarded exports, sharing their contexts and callbacks. `UPC_UserGet` resolves other players' profile IDs to their backend names (`/revival/v1/auth/users/<id>`). Unsupported Ubisoft
Connect services return `Unavailable`. Installation
language is read from `uplay_install.state` (or an explicit `installLanguage` in the
launcher's settings); store language is separate. The former emulator INI is unused.

## The game server

Layers, from bytes to gameplay:

- `wire`: encoding of values, IDs and event frames.
- `keel`: QUIC transport and handshake.
- `session`: one client connection, with its streams; it forwards client events to the player's world.
- `game`: worlds, shared player execution, input, inventory and abilities. Practice adds range stations; a match plan supplies its map, team and spawn. Match rules remain incomplete.

**Worlds.** There are three kinds: menu, Practice and match. Each running world is an instance: one task that owns its state and its members, with a fixed tick. Practice joins of the same build can share an instance through `[Practice] PlayersPerWorld`; allocated match joins share only their signed match UUID. Menus remain separate. Layers, limits and the next steps are in [multiplayer.md](multiplayer.md).

**Teams.** Gameplay admission assigns a new member to the smaller Alpha/Bravo team before constructing WorldInfo. Membership belongs to the world member, independently of faction and loadout. Team changes and explicit synchronization update the world's players, deployed NPCs and local teammate lists through the native messages. The panel's player controls use the same `team` and `teamsync` commands as the console.

**Messages.** The client sends input batches on runtime streams 2-4. A batch holds movement records and actions. Batches are retransmitted, so every action is deduplicated by its sequence number. The server acknowledges the newest prediction record; Season 3 also receives a receipt for each input sequence, including retransmissions. The server echoes accepted actions. Everything the server sends goes out on stream 2.

Season 3 may send its only full input state before other players can see it. The
server retains the received fields and reconstructs a full first state for each
new observer before forwarding ordinary deltas.

**IDs.** Events reference GUIDs by their index in a per-connection ID table. Announce every new GUID before the event that uses it.

**Admin console.** `admin.rs` listens on loopback (`XD_GAMESERVER_ADMIN`, default `127.0.0.1:20099`) for one command per line; `help` lists them and each answer is `ok <json>` or `error <message>`. Session commands take a session ID or `all` and run in that session's game task (`game/admin.rs`), so they use its build and ID table: named events resolve to the build's delimiter and GUID fields are announced first. `watch` streams the event log. The panel and `tools/gs-admin.py` are clients of this console; the panel's buttons send the same commands its Advanced console accepts. Cheats (`godmode`, `ammo`, `unlimited`) are per player and last until that player leaves the match or Practice session; the panel shows them as checkboxes on the player.

**Player data.** The backend keeps each player's store inventory, equipped cosmetics and custom loadouts ([store.md](store.md)). The game server asks the backend console (`XD_BACKEND_CONSOLE`, loopback) for them at join and saves changes there before it confirms them.

**Players.** Every join requires a signed proxy ticket (menu or Practice) carrying the player's profile ID and name. The game server asks the proxy to verify the ticket's login authentication and obtains its backend session ID. The backend checks that session before joining and every 30 seconds while connected; logout, bans, expiry or an access-mode change end the connection. Backend profile data must load before the join is accepted.

**Limits.** Runtime input and output queues each hold at most 32 messages and apply backpressure. Incoming frames are limited to 1 MiB, including their header; malformed headers and oversized messages close the connection. Session-owned tasks stop when the connection ends.

**Assignments.** Every game start opens its own UbiServices game session (`gameSessionId` in the game ticket); GET and PUT refreshes keep it. The proxy keeps a Practice assignment under that game session for the configured Practice session length. The client logs in to the proxy again with new tokens about once an hour and asks for its play token again; a play token naming another instance makes it leave its world.

**Proxy console.** `XD_PROXY_CONSOLE` (default `127.0.0.1:20097` through the service launcher) accepts `help`, `admit <authentication> <profile> <appBuildId>` and `menu <profile>` with the same line/answer format as the game-server console. `admit` resolves a currently valid proxy authentication to its backend session, checking profile and build. `menu` removes the player's Practice assignments and pushes a menu play token to their newest authenticated group channel. Without a receiving channel it reports an error and preserves the assignments. Leave Match calls it from the game server using the player from the signed join ticket.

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
  - `abilityMechanics`: abilities whose mechanic scripts have been verified for this build
  - `ultimateCharge`: reconstructed match charge rewards; absent for an unverified build
  - `factionAnnouncers`: reconstructed default announcer item IDs by faction; an empty table marks an unverified build
  - `eventSources`: values of the client's event-source enum (score popup icons)
  - `worldInfo`: the WorldInfo layout
  - `customLoadouts`: slot count and initial equipment
  - `native`: client addresses for BattleCatCore
- `store-items.json`: the store items behind cosmetics, characters, factions and weapons ([store.md](store.md)).
- `events.tsv`: the client's complete event registry.
- `event-schemas.txt`: the field layout of each event, extracted from the client's serializers.
- `feature-switches.txt`: the switch names the client knows.
- `combat.json`: reconstructed weapon damage, ranges, body-part multipliers, projectile limits and attachment bonuses; an empty table marks combat values not yet reconstructed for that build.
- `matchmaking.json`: native mode and logical map IDs, compatible pairs, world IDs and the server's playlist IDs. The menu and proxy read this same catalog.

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

`server/server.ini` is the source checkout's host configuration; the runnable server
uses the file in its own folder. `server/config.cjs` validates it and the service
launcher passes resolved settings to the child processes. The backend also uses
this reader when started directly. It does not load `.env`. Account storage and
certificate directories are resolved once so backend and proxy share the same paths.
Environment overrides are available for tests and process launchers; they are not
additional configuration files. `[Backend]`, `[TLS]` and `[Logging]` contain the
backend settings alongside the common addresses and ports in `[Server]`.

`data/content/` holds:

- `maps.json`: map names and the Practice Zone's entry spawn, station volumes, target NPCs, collision boxes and native refill script
- `factions.json`: each faction's abilities and ultimate
- `characters.json`: characters and their default outfits
- `practice-loadouts.json`: the Practice presets
- `weapons/`: ammunition and attachment sockets
- `abilities/` and `gadgets/`: one file per item ([abilities.md](abilities.md))

**Data packs.** Map collision (`.bccol`) and navigation (`.bcnav`) are baked from the game files of each client
build and stay out of the repository. The data repository named in `data/data-packs.json` stores every file once, as
`<sha256>.z` (zlib) in the release that first needed it, so builds and versions that share a map share its file. Each
build version's release `<appBuildId>-v<version>` carries its manifest: each `<kind>/<map file>` with its SHA-256,
size, compressed size and the release holding it. `python tools/package_data.py <build folder> <version>` asks
GitHub which files are published and writes the manifest and only the new files for upload. The panel's Data packs
page lists the newest version of each build, checks the manifest (only `collision|navigation/<map>` files, digests,
sizes and release names), copies files another installed build already has, fetches the rest, verifies each, and
then replaces the installed files and records them in `data/packs/<build folder>.json`; files stay at
`data/<kind>/<build folder>/`. `server/data-packs.cjs` lets the services serve only the allowed builds whose recorded
files match; without any the server does not start. A package built with locally baked data records it as version 0, unless the panel installed a published pack with the same files.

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
