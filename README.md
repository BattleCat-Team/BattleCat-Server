# BattleCat – Server

BattleCat replaces XDefiant's online services, so you can play the game again
on your own or a community server. This repository is the server side: game
server, backend, proxy, panel and the game data they read.

Supported versions:

- **Season 2** (`s02_65`)
- **Season 3** (`main_1963`, the final release)

> [!NOTE]
> No game files are included. Players need their own patched copy of XDefiant
> and the BattleCat client.

## What is in here

| Folder | What it is |
| --- | --- |
| `server/gameserver` | Game server (Rust): worlds, matches, bots, hit checks |
| `server/backend` | Backend (Node.js): sign-in, profiles, store, matchmaking, news |
| `server/proxy` | TLS proxy in front of the backend (Node.js) |
| `server/panel` | BattleCatPanel (Rust, egui): starts the server, edits settings, manages players and data packs |
| `server/server.ini` | Server settings |
| `data` | Facts every part reads: per-build profiles and event catalogs (`data/builds`), game content (`data/content`), the data-pack list |
| `tools` | Certificate provisioning and the data-pack installer the start scripts use |
| `docs` | Overview, hosting, Docker, Linux, multiplayer and store |

## Building and starting

You need Rust (stable), Node.js 24+ and Python 3.11+ (`pip install -r
tools/requirements.txt` for the certificates). On Windows also Visual Studio
2026 with *Desktop development with C++*.

- **Windows:** run `Build.bat`. It installs the Node dependencies, builds
  `BattleCat.sln` (`Release|x64`), creates the certificates
  (`BATTLECAT_TLS=own-ca` for your own CA) and packages the server in
  `output\server`, the folder to ship. A rebuild keeps its `server.ini`, news and
  news images. Start it with its `Start-Server.bat`, or
  open `BattleCatPanel.exe`, install the data pack for each season on the
  **Data packs** page and press **Start server**.
- **Linux:** `./Start-Server.sh` builds the game server on first use, creates
  the certificates, installs the allowed data packs and starts everything; see
  [docs/linux.md](docs/linux.md).
- **Docker:** `docker compose up`; see [docs/docker-and-federation.md](docs/docker-and-federation.md).

The tools repository's `Build.bat` packages client and server together with the
same packaging (`tools/package_server.py`).

Tests: `cargo test` in `server/gameserver` and `server/panel`, `npm test` in
`server/backend` and `server/proxy`, `python -m unittest discover -s tools -p "test_*.py"`.

## Hosting

Settings live in `server.ini` and can be edited on the panel's Settings page.
Restart the server after changes. The important ones:

| Setting | Values |
|---|---|
| `Mode` | `open` (any name) or `accounts` (password required) |
| `AllowedBuilds` | `all`, `main_1963`, `s02_65` or a comma-separated list |
| `ListenAddress` | `0.0.0.0` to accept other computers |
| `PublicAddress` | The address players connect to |
| `Season2Port`, `Season3Port` | Game server port per season |
| `Bots` | `Off`, `Weak`, `Medium`, `Strong` or `Random` (mixed, at most one Strong per team) |
| `HitChecks` | `Block` refuses impossible hits, `Log` only records them |
| `DiscordURL`, `GitHubURL` | HTTPS links the in-game overlay (Ubisoft Connect button) offers |

Without a certificate Windows trusts, the server signs its own; the launcher
remembers that key on first contact and refuses the server if it changes.

**In-game news** are in `server/backend/config/news.json` and update without a
restart. `title`, `body` and `image` can be a single text or one per language
(`{"en": "…", "de": "…"}`, `en` is the fallback).

| Document | Contents |
|---|---|
| [docs/overview.md](docs/overview.md) | How the parts fit together; start here |
| [docs/hosting.md](docs/hosting.md) | Hosting over the Internet |
| [docs/vps-sizing.md](docs/vps-sizing.md) | Server sizing |
| [docs/linux.md](docs/linux.md) | Running the server on Linux |
| [docs/multiplayer.md](docs/multiplayer.md) | Worlds, matchmaking, game modes and bots |
| [docs/store.md](docs/store.md) | Store items, ownership and loadouts |

## License

Third-party licenses: [THIRD-PARTY-NOTICES.txt](THIRD-PARTY-NOTICES.txt).
BattleCat's own code has no license yet.
