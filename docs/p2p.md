# Player-hosted matches

The central server signs players in, matches them, connects their PCs and keeps their progress. It runs no game worlds. Those run on the players' PCs, so a central server for hundreds of players needs little more than a small VPS.

## Who runs what

| Where | What |
| --- | --- |
| Central server | Backend (accounts, progression, store, friends), proxy (queues, lobbies, votes) and the **hub** (`server/proxy/src/p2p`), which links the players' PCs |
| Every player's PC | The game, and the **host program** (`BattleCatHost.exe`): the BattleCat game server in its `peer` mode, started and stopped by the launcher with the game |

The host program runs the player's own menu and Practice world. If the player is picked as host, it also runs the match: the same simulation, bots and hit checks as a dedicated server. It has no window and no admin rights, and the player forwards no ports.

```
 Player A                         Central server                        Player B (host)
 game ── QUIC, loopback ──┐      backend · proxy · hub                 ┌── game
        host program A ───┼── TLS link ──┘       └── TLS link ─────────┼── host program B (match)
                          └────────── UDP, punched or relayed ─────────┘
```

## From the queue to a match

1. The lobby votes and waits as before. When the match is due, the hub picks up to three possible hosts among the players who allow hosting and have the map's data, and opens a path from every player to each of them.
2. Both ends of a path send small signed probes to each other's addresses at the same time. The first probe out of each router opens that router for the answer; this is the hole punching. Most pairs connect well within a second.
3. After at most 3 seconds the hub picks the host. Direct connections win over relayed ones, then lower and more even ping. A player who dropped a match as host in the last 10 minutes, or already hosts one, is picked less often.
4. Every player gets a ticket for an address on their own PC, where their host program forwards the game's traffic to the match host. The host only admits players whose login the central server confirms.

Paths in a match are checked all the time. If a direct path dies, it moves to the relay without leaving the match.

## When no direct path is possible

| Player's router | Joins a host behind a normal router | Joins a host with an open address |
| --- | --- | --- |
| Normal (the same public port for every destination) | direct | direct |
| Symmetric (a new port per destination; many mobile and carrier networks) | direct if the host's router allows it, otherwise relayed | direct |
| UDP only to known servers | relayed | relayed |

The relay forwards only that player's packets through the central server. In a local 12-slot match with bots it used 0.4 Mbit/s for one player, both directions together. `Relay=false` turns it off: a player who cannot be reached directly then has to leave the lobby.

## When the host leaves

- **The host leaves the match but keeps the game open:** the match goes on. Their PC hosts it in the background.
- **The host closes the game, crashes or loses the connection:** the match ends and everyone returns to the menu within about 5 to 10 seconds. XP earned up to the last report (every 10 seconds) is kept; the match counts as neither a win nor a loss. The match does not move to another host yet.

## Settings

`[PeerToPeer]` in `server.ini`; in Docker the variables in parentheses.

| Setting | Meaning |
| --- | --- |
| `PeerPort` (`XD_PEER_PORT`) | TCP for the links, UDP for address checks and the relay; UDP `PeerPort` + 1 for the second address check. Default 11007 |
| `Relay` (`XD_PEER_RELAY`) | Relay for players without a direct path |
| `MaxRelayedPlayers` (`XD_PEER_MAX_RELAYED`) | Relayed players at once. More are treated as unreachable |
| `RelayKbitPerPlayer` (`XD_PEER_RELAY_KBIT`) | Bandwidth limit of one relayed player |
| `StunServers` (`XD_PEER_STUN_SERVERS`) | Other STUN servers (`host:port`) that tell players their public address |
| `BindLoginsToAddress` (`XD_PEER_BIND_LOGINS`) | A login only works from the address it was made from |

**A central server behind a NAT or tunnel** (for example WireGuard from a VPS to a PC at home) sees every player with the tunnel's address. Set `StunServers` to public STUN servers, or run this server where the real addresses arrive; otherwise nobody connects directly. Set `BindLoginsToAddress=false` there too, because it cannot tell players apart.

The link uses the backend's certificate and the launcher pins its key, so a TLS-terminating reverse proxy in front of `PeerPort` does not work.

## What players should know

- **Addresses:** players in a lobby exchange their public IP addresses, as in every peer-to-peer game. Players who do not want that should not use a player-hosted server: a hosting switch that is off still shares the address with the host.
- **Allow hosting** in the launcher settings is on by default. Hosting a 12-slot match with bots used about 15% of one CPU core and 300 MB of memory on the development PC. Upload grows with the human players; a relayed player used 0.4 Mbit/s.
- **Map data:** the launcher downloads it in the background while no game runs (Season 3: 812 MB, Season 2: 214 MB). Each finished map can be hosted at once. Players with hosting off download nothing.
- **Windows Firewall** may ask about `BattleCatHost.exe`. Either answer works, because the host program always sends first.

## Trust

A host runs the match, so a modified host program could report false results. The central server limits the damage but cannot prevent it:

- Results and progress are accepted only from the host the hub picked, only for players of that match, and once per match.
- XP is limited per minute, per match and per hour, also on a standalone server. The limits are those of `[Federation]`.
- A host sees the login of a player who joins. With `BindLoginsToAddress` it works only from that player's address, so a host can misuse it only from the same network.

Community events where results matter belong on a dedicated server.

## Limits of this version

- No host migration.
- Direct paths use IPv4. Players with IPv6 only are relayed.
- The admin panel is not part of this project's package; its game-server page expects a dedicated server. Use the consoles on `127.0.0.1:20097` (proxy: `matches` also lists peers, paths and the relay) and `127.0.0.1:20098` (backend).

## Testing on one PC

```sh
node tools/nat-simulator.cjs                 # home routers: 12100 open, 12101 normal, 12102 symmetric, 12103 UDP only to the server
```

Start each client's launcher with `BATTLECAT_P2P_TEST_NAT=127.0.0.1:<router port>` to put it behind that router (`SERVER_PORTS=<PeerPort>,<PeerPort+1>` if the server does not use the default ports). `BATTLECAT_P2P_ADMIN=127.0.0.1:<port>` opens that client's game-server console. `server/proxy/test/peer-program.test.cjs` runs the built host program through all router pairs.

Logs: `peer-*` events in the proxy log on the server; `%LOCALAPPDATA%\BattleCat-P2P\host` on the player's PC.
