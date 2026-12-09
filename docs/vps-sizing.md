# Server Benchmarks & VPS Sizing Guide

## Gameserver Benchmark Results (30 Hz Tick Rate, 12-Bot Matches)

Measured using `battlecat-gameserver simulate` (12 bots, 5 in-game minutes, 9,090 ticks per run) before and after BVH single-pass nearest-hit raycasting (`impact`/`obstacle`/`contact`), per-tick bot allocation hoisting, and thin-LTO:

| Map / Mode | Metric | Baseline | Pass 1 (BVH + LTO) | Pass 2 (+ Bot Sight/Route) | Total Improvement |
| --- | --- | --- | --- | --- | --- |
| Arena / Domination | Mean tick | 637 µs | 515 µs | **325 µs** | **-49.0%** |
| Arena / Domination | P95 tick | 1,468 µs | 987 µs | **588 µs** | **-59.9%** |
| Arena / Domination | Bot `sight` | 246 µs | 225 µs | **68 µs** | **-72.4%** |
| Arena / Domination | Bot `think` | 145 µs | 91 µs | **81 µs** | **-44.1%** |
| National Zoo / Escort | Mean tick | 757 µs | 633 µs | **388 µs** | **-48.7%** |
| National Zoo / Escort | P95 tick | 1,920 µs | 1,626 µs | **985 µs** | **-48.7%** |
| National Zoo / Escort | Bot `sight` | 314 µs | 317 µs | **87 µs** | **-72.3%** |
| National Zoo / Escort | Bot `think` | 322 µs | 190 µs | **158 µs** | **-50.9%** |

- **Tick budget at 30 Hz**: `33,333 µs` (33.3 ms).
- **Peak RSS (12-bot Arena Domination)**: `282.9 MB` (includes all navmeshes + 1 loaded map BVH).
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
