# Docker Deployment & Interconnected Federation

## Quick Start (New Users)

1. Copy `.env.example` to `.env` and set `XD_PUBLIC_ADDRESS` to your server's LAN IP or domain.
2. Ensure `data/` contains your installed build data packs (and `server/certs/` contains your TLS certificates, or leave empty to auto-generate).
3. Start the stack:

- **Standalone / Offline mode** (local SQLite, no external DBs):
  ```bash
  docker compose up -d --build
  ```
- **Central Hub mode** (MongoDB + Redis, canonical progression + revocable node keys):
  Set in `.env`:
  ```env
  XD_FEDERATION_ROLE=central
  XD_MONGO_URL=mongodb://mongo:27017
  XD_REDIS_URL=redis://redis:6379
  ```
  Then start:
  ```bash
  docker compose --profile central up -d --build
  ```
- **Regional Gameserver Node** (runs only `battlecat-gameserver` + lightweight HTTPS relay to Central; holds no accounts, no DB, no `matchKey`, needs only inbound UDP `20003` + outbound HTTPS `443` to Central):
  Set in `.env`:
  ```env
  XD_FEDERATION_ROLE=node
  XD_FEDERATION_REGION=US-East
  XD_PUBLIC_ADDRESS=<us-vps-public-ip>
  XD_CENTRAL_URL=https://<central-host>
  XD_NODE_KEY=bc_node_<key-from-central>
  ```
  Then start:
  ```bash
  docker compose up -d --build
  ```

## Managing Node Keys on Central

Run console commands against the Central backend console (`127.0.0.1:20098` inside the container):

```bash
# Issue a new revocable node key (printed once)
docker exec battlecat-server node -e 'const n=require("net").connect(20098,"127.0.0.1",()=>n.write("node-create US-East-1 US-East\n"));n.on("data",d=>{process.stdout.write(d);n.end();});'

# List all registered nodes / active regional nodes
docker exec battlecat-server node -e 'const n=require("net").connect(20098,"127.0.0.1",()=>n.write("node-list\n"));n.on("data",d=>{process.stdout.write(d);n.end();});'
docker exec battlecat-server node -e 'const n=require("net").connect(20098,"127.0.0.1",()=>n.write("node-active\n"));n.on("data",d=>{process.stdout.write(d);n.end();});'

# Immediately revoke a compromised or misbehaving node
docker exec battlecat-server node -e 'const n=require("net").connect(20098,"127.0.0.1",()=>n.write("node-revoke <nodeId>\n"));n.on("data",d=>{process.stdout.write(d);n.end();});'

# Audit recent anti-XP-exploit anomalies
docker exec battlecat-server node -e 'const n=require("net").connect(20098,"127.0.0.1",()=>n.write("node-audit all\n"));n.on("data",d=>{process.stdout.write(d);n.end();});'
```

## Anti-XP-Exploit Protections (Central Mode)

- **Revocable per-node keys**: SHA-256 hashed at rest; revocation is cached in Redis and enforced immediately.
- **Single-use match nonces**: Prevents replay of end-of-match progression payloads.
- **Playtime & rate ceilings**: Matches shorter than `MinMatchSeconds` award 0 XP; match XP and weapon XP are bounded by `MaxXpPerMinute`, `MaxMatchXp`, `MaxWeaponXpPerMatch`, and scaled down by bot ratio.
- **Rolling hourly ceiling**: `MaxHourlyXp` in Redis caps per-player XP gain per rolling hour.
- **Auto-quarantine**: Nodes that trigger 5+ anomalies within an hour are automatically quarantined until restored by the Central operator.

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
