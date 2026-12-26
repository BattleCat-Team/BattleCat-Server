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
