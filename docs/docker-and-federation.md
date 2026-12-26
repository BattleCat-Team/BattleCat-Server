# Docker Deployment, Featured Servers & Interconnected Federation

## Quick Start

1. Copy `.env.example` to `.env` and set `XD_PUBLIC_ADDRESS` to your server's public IP or domain.
2. Ensure `data/` contains your installed build data packs (and `server/certs/` contains your TLS certificates, or leave empty to auto-generate).
3. Start the stack:

- **Standalone / Offline mode** (local SQLite, no external DBs):
  ```bash
  docker compose up -d --build
  ```
- **Central Hub mode** (canonical BattleCat server — Discord OAuth, bans, anti-cheat, progression, playlists, friends):
  Set in `.env`:
  ```env
  AUTH_MODE=discord
  XD_FEDERATION_ROLE=central
  XD_MONGO_URL=mongodb://mongo:27017
  XD_REDIS_URL=redis://redis:6379
  XD_FEDERATION_ENFORCE_VERSION=true
  ```
  Then start:
  ```bash
  docker compose --profile central up -d --build
  ```
- **Trusted Community Node** (featured community server):
  Set in `.env` (no Discord `ClientSecret` is required on community nodes — Discord auth is delegated through Central):
  ```env
  AUTH_MODE=discord
  XD_GAMESERVER_HIT_CHECKS=Block
  XD_FEDERATION_ROLE=node
  XD_CENTRAL_URL=https://185.246.152.87
  XD_NODE_KEY=bc_node_<key-from-central>
  # Opt-in sync (Central also controls per-node permissions):
  XD_FEDERATION_SYNC_PROGRESSION=false
  XD_FEDERATION_SYNC_PLAYLISTS=false
  XD_FEDERATION_SYNC_FRIENDS=false
  ```
  Then start:
  ```bash
  docker compose up -d --build
  ```

## Always-On Rules for Trusted Community Nodes

- **Central Discord Auth & SSO**: Players already signed in to BattleCat Official get automatic one-click SSO into featured community servers; players not yet signed in go through Discord OAuth proxied by Central. Community servers never hold Discord OAuth secrets.
- **Central Bans + Local Server Bans**: Nodes continuously sync the Central ban list into a separate `central_banned` flag. Central bans immediately block sign-in and revoke sessions on every node, while community operators can still add/remove server-specific bans with `ban <profile>` / `unban <profile>` without affecting other servers.
- **Anti-Cheat Enforcement & Reporting**: Nodes must run `[AntiCheat] HitChecks=Block` (startup fails if set to `Log`). Match anti-cheat telemetry (`shotsOverCadence`, `implausibleMoves`, `rejectedHits`) is reported automatically to Central.
- **Version Enforcement (Soft Block)**: Nodes report their running build version on heartbeat. When a node falls behind Central's version, Central marks it `outdated` and pauses official progression sync until updated during maintenance, while still allowing players to connect.

## Opt-In Sync Capabilities

Each community node picks what to opt into in `server.ini` / `.env`, and Central authorizes each capability per node (`effective = nodeRequested && centralAllowed`):

- **Progression (`SyncProgression=true`)**: Syncs player progression, inventory, cosmetics, loadouts, boosters, challenges, and prestige with Central. Central pushes its canonical progression policy (`Unlocks`, `UnreleasedStoreItems`, `BotXpMultiplier`, `Bots`, and anti-exploit limits) on heartbeat so synced nodes always mirror official progression rules.
- **Playlists (`SyncPlaylists=true`)**: Mirrors Central's `[Playlist ...]` sections into `backend/data/synced-playlists.ini`, which the proxy serves automatically while locking local playlist edits.
- **Friends List (`SyncFriends=true`)**: Proxies friend lists, searches, and friend requests through Central so players keep the same friends across BattleCat Official and opted-in community servers.

## Publishing Featured Servers in the Launcher

The launcher loads `featured-servers.json` from the `main` branch of `BattleCat-Team/BattleCat-Assets` (with a built-in fallback for `https://185.246.152.87` and local offline caching). See [featured-servers.example.json](featured-servers.example.json) for the schema:

```json
{
  "version": 1,
  "servers": [
    {
      "id": "battlecat-official",
      "name": "BattleCat Official",
      "address": "https://185.246.152.87",
      "official": true,
      "region": "EU",
      "description": "Official BattleCat main server.",
      "discordUrl": "https://discord.gg/battlecat"
    },
    {
      "id": "community-na-1",
      "name": "NA Community Hub",
      "address": "https://na.community.example",
      "region": "NA",
      "description": "Custom high-tempo playlists hosted in North America.",
      "discordUrl": "https://discord.gg/example",
      "websiteUrl": "https://community.example"
    }
  ]
}
```

## Managing Nodes & Audits on Central

Run console commands against the Central backend console (`127.0.0.1:20098` inside the container):

```bash
# Issue a new revocable node key (printed once) with explicit permissions
docker exec battlecat-server node -e 'const n=require("net").connect(20098,"127.0.0.1",()=>n.write("node-create EU-Community {\"allowProgression\":true,\"allowPlaylists\":true,\"allowFriends\":true}\n"));n.on("data",d=>{process.stdout.write(d);n.end();});'

# Update a node's sync permissions live without rotating its key
docker exec battlecat-server node -e 'const n=require("net").connect(20098,"127.0.0.1",()=>n.write("node-update <nodeId> {\"allowProgression\":false}\n"));n.on("data",d=>{process.stdout.write(d);n.end();});'

# List registered nodes, versions, outdated state, and effective sync flags
docker exec battlecat-server node -e 'const n=require("net").connect(20098,"127.0.0.1",()=>n.write("node-list\n"));n.on("data",d=>{process.stdout.write(d);n.end();});'

# Immediately revoke or restore a node key
docker exec battlecat-server node -e 'const n=require("net").connect(20098,"127.0.0.1",()=>n.write("node-revoke <nodeId>\n"));n.on("data",d=>{process.stdout.write(d);n.end();});'

# Audit recent anti-XP-exploit anomalies
docker exec battlecat-server node -e 'const n=require("net").connect(20098,"127.0.0.1",()=>n.write("node-audit all\n"));n.on("data",d=>{process.stdout.write(d);n.end();});'

# Inspect anti-cheat reports submitted by community nodes and Central
docker exec battlecat-server node -e 'const n=require("net").connect(20098,"127.0.0.1",()=>n.write("node-anticheat all\n"));n.on("data",d=>{process.stdout.write(d);n.end();});'
```

## Anti-XP-Exploit Protections (Central Mode)

- **Revocable per-node keys**: SHA-256 hashed at rest; revocation is cached in Redis and enforced immediately.
- **Single-use match nonces**: Prevents replay of end-of-match progression payloads.
- **Playtime & rate ceilings**: Matches shorter than `MinMatchSeconds` award 0 XP; match XP and weapon XP are bounded by `MaxXpPerMinute`, `MaxMatchXp`, `MaxWeaponXpPerMatch`, and scaled down by bot ratio.
- **Rolling hourly ceiling**: `MaxHourlyXp` in Redis caps per-player XP gain per rolling hour.
- **Auto-quarantine**: Nodes that trigger 5+ anomalies within an hour are automatically quarantined until restored by the Central operator.

## Official Extension VPS Workers (Regional Dedicated Servers)

Official Extension VPS servers are community-provided VPS instances under the BattleCat team's SSH control. Unlike standalone featured servers, an extension VPS runs **only** `battlecat-gameserver worker` and connects back to Main's Extension Hub over pinned TLS (`11009/tcp`):

- Players stay on **BattleCat Official** (`185.246.152.87`) with one shared account, party, friends list, chat, and matchmaking pool.
- The launcher pings every online official extension region (via each worker's lightweight TCP ping port, default `20001/tcp`) and defaults to **Auto (closest)** with an optional manual region override.
- Menus & Practice Zone run on the player's closest extension VPS.
- Matchmaking prefers same-region lobbies and spills over to the lowest-ping cross-region lobby after `SpilloverSeconds` (default 20s); each match is hosted on the extension VPS with the lowest average/worst-case ping for its lobby.

### 1. Enable the Extension Hub on Main
In Main's `.env` (or `server.ini` `[Extensions]`):
```env
XD_EXTENSIONS_ENABLED=true
XD_EXTENSIONS_PORT=11009
XD_EXTENSIONS_LOCAL_REGION=EU
XD_EXTENSIONS_LOCAL_LABEL=EU (Main)
XD_EXTENSIONS_SECRET=<generate-a-long-random-secret>
XD_EXTENSIONS_SPILLOVER_SECONDS=20
```
Print Main's 64-hex SPKI certificate pin (for `XD_EXTENSION_KEY`):
```bash
openssl x509 -in server/certs/probe-server.pem -pubkey -noout | openssl pkey -pubin -outform der | openssl dgst -sha256 -hex
```

### 2. Deploy a Community-Provided Extension VPS (via SSH)
Clone `BattleCat-Server`, place the game data packs in `./data`, set `.env`:
```env
XD_EXTENSION_HUB=185.246.152.87:11009
XD_EXTENSION_KEY=<64-hex-spki-pin-from-main>
XD_EXTENSION_SECRET=<same-secret-as-main>
XD_EXTENSION_ID=na-east-1
XD_EXTENSION_REGION=NA-East
XD_EXTENSION_LABEL=North America (East)
XD_EXTENSION_PUBLIC_ADDRESS=<vps-public-ip>
XD_EXTENSION_PING_PORT=20001
```
Start the worker:
```bash
docker compose -f docker-compose.extension.yml up -d --build
```
Check connected extension workers from Main's proxy console (`127.0.0.1:20097`):
```bash
docker exec battlecat-server node -e 'const n=require("net").connect(20097,"127.0.0.1",()=>n.write("extensions\n"));n.on("data",d=>{process.stdout.write(d);n.end();});'
```

## Backups

`tools/backup/` backs up what cannot be recreated, on the Docker host, while the server keeps running: the account
database (accounts, progression, friends, parties, loadouts), the federation database, the shared MongoDB progression
and the configuration (`.env`, `docker-compose.yml`, `server.ini`, `config.cjs`, certificates). Redis only holds a cache.

```bash
sudo sh tools/backup/install.sh                    # install or update; also makes a backup
sudo systemctl start battlecat-backup.service      # make a backup now
systemctl list-timers battlecat-backup.timer       # next run
journalctl -u battlecat-backup.service -n 5        # last results
```

It runs every six hours and writes `/var/backups/battlecat/battlecat-<UTC time>.tar.gz`. Every archive is kept for 7
days, then the newest of each day for 60 days. Paths and retention are environment variables at the top of
`battlecat-backup.py`; set them with `systemctl edit battlecat-backup.service`. **Archives contain password hashes,
node keys and TLS keys**: copy them only to a place you trust.

### Restore

This replaces the current data and disconnects everyone. Run it as root in the server's directory.

```bash
mkdir /root/restore && tar -xzf /var/backups/battlecat/battlecat-<UTC time>.tar.gz -C /root/restore --strip-components=1
docker compose stop battlecat
DATA=$(docker volume inspect battlecat_battlecat_data --format '{{.Mountpoint}}')
mkdir /root/before-restore && cp -a "$DATA"/*.sqlite* /root/before-restore/
rm -f "$DATA"/accounts.sqlite-* "$DATA"/federation.sqlite-*      # write-ahead logs of the replaced databases
cat /root/restore/accounts.sqlite > "$DATA/accounts.sqlite"      # keeps the file's owner
cat /root/restore/federation.sqlite > "$DATA/federation.sqlite"
docker exec -i battlecat-mongo mongorestore --archive --drop < /root/restore/mongo.archive
docker compose start battlecat
```
