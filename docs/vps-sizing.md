# Server Benchmarks & VPS Sizing Guide

## Gameserver Benchmark Results (30 Hz Tick Rate, 12-Bot Matches)

Measured on one core of a Ryzen 7 7800X3D with `battlecat-gameserver simulate <map> <mode> --build season3 --max-minutes 4` (12 medium bots, 7,272 ticks, median of three runs). Virtual CPUs are slower: repeat the command on the target host before sizing it.

| Map / Mode | Mean tick | P95 tick | Longest tick | Bot `sight` | Bot `think` |
| --- | --- | --- | --- | --- | --- |
| Arena / Domination | 359 µs | 1,136 µs | 8.9 ms | 21 µs | 190 µs |
| Razia's Realm / Occupy | 421 µs | 1,467 µs | 10.6 ms | 19 µs | 272 µs |
| National Zoo / Escort | 487 µs | 815 µs | 88.6 ms | 16 µs | 335 µs |

- **Long ticks on National Zoo / Escort**: one bot's route search over its large navigation mesh (about 66,000 triangles, Arena has 11,500) can take longer than a whole tick.
- **Tick budget at 30 Hz**: `33,333 µs` (33.3 ms).
- **Peak RSS (12-bot Arena Domination)**: `334 MB` (includes all navmeshes + 1 loaded map BVH).
- **Shared map memory**: Collision BVHs are loaded lazily once per map and shared across all matches via `Arc<Shape>`. Across all maps in a season, peak shared collision memory is ~1.5–2.5 GB; each active match adds ~2–4 MB.
- **Bandwidth per player**: ~0.25 Mbps average (~15–25 KB/s down, ~5–10 KB/s up at 30 Hz).

## VPS Sizing Recommendations

Assumptions: dedicated/modern vCPUs (EPYC / Xeon / Ryzen), 30 Hz tick rate, 12-player matches (mix of humans + bots), keeping peak CPU utilization below 60% for p99 tick headroom.

| Concurrent Players | Active Matches (12p) | Recommended Role | vCPU | RAM | Network | Storage (NVMe) |
| --- | --- | --- | --- | --- | --- | --- |
| **12–24** (friends / LAN) | 1–2 | All-in-one (Standalone or Central) | 2 vCPU (or Intel N100) | 4 GB | 20 Mbps | 10 GB |
| **50–100** (small community) | 5–9 | All-in-one Central (Mongo + Redis) | 4 vCPU | 8 GB | 100 Mbps | 20 GB |
| **250** (medium community) | ~21 | Central + 1–2 Edge Nodes (or 1 beefy box) | 6–8 vCPU | 12–16 GB | 250 Mbps | 40 GB |
| **500** (large hub) | ~42 | Dedicated Central (4 vCPU / 8 GB) + 2× Edge Nodes (6 vCPU / 8 GB each) | 16 vCPU total | 24 GB total | 500 Mbps+ | 60 GB |
| **1,000+** (multi-region) | ~84+ | Dedicated Central (8 vCPU / 16 GB, MongoDB + Redis) + 4× Regional Edge Nodes (8 vCPU / 12 GB each) | 40 vCPU total | 64 GB total | 1 Gbps+ | 100 GB+ |

### Notes
- **All-bot matches are the CPU worst-case** (12 AI brains running sight + pathfinding). All-human matches use ~40–50% less CPU per tick, offset slightly by QUIC encryption/UDP I/O.
- **60 Hz tick rate** doubles CPU and bandwidth requirements — cut the player-per-vCPU capacity in half if raising `TickRate=60`.
- **Single-process limit**: `server.ini` defaults to `MaxConnections=256` and `MaxWorlds=256`. Beyond ~250 concurrent players, horizontally scaling with interconnected **Edge Nodes** (`Role=node`) pointing to your **Central Hub** (`Role=central`) is both cleaner and keeps latency low per region.
