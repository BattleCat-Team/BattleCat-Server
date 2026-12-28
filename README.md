# BattleCat – Server

BattleCat replaces XDefiant's online services, so you can play the game again
on your own or a community server. This repository is the server side: game
server, backend, proxy, panel and the game data they read.

Supported versions:

- **Season 2** (`s02_65`) (partially)
- **Season 3** (`main_1963`, the final release)

> [!NOTE]
> No game files are included. Players need their own copy of XDefiant and the
> BattleCat client to play.

## Disclaimer & Notice to Ubisoft

Nobody makes money with BattleCat, in any part of the project. No donations,
no pay-to-play servers, no premium features, no ads, no paid access. It is a
free, non-commercial preservation project done in our free time.

BattleCat is not affiliated with or endorsed by Ubisoft. XDefiant and its
assets belong to Ubisoft. This repository contains no game files and never
will: you need your own copy of the game.

We have full respect for Ubisoft's intellectual property. If Ubisoft ever
requests that this project be taken down, simply reach out to us directly on
Discord (https://discord.gg/Q6hSpxJw79) or via GitHub - we will comply
immediately, remove the project, and under no circumstances re-upload or
redistribute it.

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
| `Mode` | `open` (any name), `accounts` (password required) or `discord` (Discord sign-in) |
| `AllowedBuilds` | `all`, `main_1963`, `s02_65` or a comma-separated list |
| `ListenAddress` | `0.0.0.0` to accept other computers |
| `PublicAddress` | The address players connect to |
| `MaxPlayers` | `-1` (unlimited), `0` (maintenance mode, bypass roles only) or `1–10000` (cap with waiting queue) |
| `DedicatedEnabled` | `true` or `false` — run matches on this server (can be combined with `[PeerToPeer]` for hybrid mode) |
| `[PeerToPeer] Enabled` | `true` or `false` — allow player-hosted matches (requires `11007/tcp`, `11007/udp`, `11008/udp`) |
| `Season2Port`, `Season3Port` | Game server port per season |
| `Bots` | `Off`, `Weak`, `Medium`, `Strong` or `Random` (mixed, at most one Strong per team) |
| `HitChecks` | `Block` refuses impossible hits, `Log` only records them |
| `DiscordURL`, `GitHubURL` | HTTPS links the in-game overlay (Ubisoft Connect button) offers |

Without a certificate Windows trusts, the server signs its own; the launcher
remembers that key on first contact and refuses the server if it changes.

**In-game news** are in `server/backend/config/news.json` and update without a
restart. `title`, `body` and `image` can be a single text or one per language
(`{"en": "…", "de": "…"}`, `en` is the fallback).

**The rewards track** (Season 3) gives players cosmetics for XP. Edit its tracks,
costs and rewards on the panel's Rewards track page; see
[docs/rewards-track.md](docs/rewards-track.md).

**Badges** (Season 3): what each one counts is in [docs/badges.md](docs/badges.md).

| Document | Contents |
|---|---|
| [docs/overview.md](docs/overview.md) | How the parts fit together; start here |
| [docs/hosting.md](docs/hosting.md) | Hosting over the Internet |
| [docs/vps-sizing.md](docs/vps-sizing.md) | Server sizing |
| [docs/linux.md](docs/linux.md) | Running the server on Linux |
| [docs/docker-and-federation.md](docs/docker-and-federation.md) | Docker deployment and server federation |
| [docs/multiplayer.md](docs/multiplayer.md) | Worlds, matchmaking, game modes and bots |
| [docs/store.md](docs/store.md) | Store items, ownership and loadouts |

## License

BattleCat's own code is licensed under the GNU General Public License v3.0
([LICENSE](LICENSE)). Third-party libraries and their licenses are listed in
[THIRD-PARTY-NOTICES.txt](THIRD-PARTY-NOTICES.txt).

## Credits

Match replays and the choice of respawn points are inspired by [Xdefiant-Randoms](https://github.com/Xdefiant-Randoms).

Based on xd-server by bodnjenie - https://github.com/Xdefiant-Randoms/xd-server
