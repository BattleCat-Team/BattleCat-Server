# Running BattleCat on Linux

The server (backend, proxy, game server) is native Linux. The client is the
Windows build running under Proton via umu-launcher: the launcher starts
`XDefiant.exe` suspended inside the same prefix and injects `BattleCat.dll`
exactly as on Windows, so no client code path changes.

## Server

Prerequisites: Rust (stable), Node.js 24+, Python 3.11+ (with `cryptography`,
installed on first run).

```sh
./Start-Server.sh   # first-time setup, then start (local mode by default)
```

`Start-Server.sh` covers first-time setup in order: it builds the game server
if missing, provisions certificates, installs Node dependencies, and downloads
any missing data packs (`python3 tools/install-data-packs.py`, the headless
equivalent of the panel's Data packs page). The panel also builds and runs on
Linux (`cargo build --release --manifest-path server/panel/Cargo.toml`); it
needs the usual egui system libraries (X11/Wayland).

Ports are the same as on Windows (`server.ini`). Binding the default backend
port 443 needs privileges on Linux: either allow unprivileged low ports once
(`sudo sysctl -w net.ipv4.ip_unprivileged_port_start=443`, or `=0`), or serve
on high ports, e.g. `PORT=10443 WS_PORT=8444 ./Start-Server.sh`, and give
players/launcher the matching address (`https://host:10443`).

## Client

The client side (Proton helpers, `umu-play.sh`) is described in the client
repository's `docs/linux.md`.

## Verified

Season 3 client (`main_1963`) under GE-Proton 11 with a local server: backend
login/profile/store traffic, UPC session and ticket flow, proxy channels and
the client core (routing, CRC, certificate bypass) all work. Automated menu
input is not covered; the title screen press is manual.
