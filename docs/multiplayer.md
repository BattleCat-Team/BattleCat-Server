# Multiplayer architecture

How the game server hosts worlds and the players in them. Practice worlds can hold several players (`[Practice] PlayersPerWorld`); every other join starts its own world.

## Layers

| Layer | Code | Owns | Lives |
| --- | --- | --- | --- |
| Transport | `keel`, `session.rs` | QUIC connection, streams, handshake, outgoing queue | per connection |
| Connection | `game/connection.rs` | requests that need the backend or proxy first: cosmetics, outfits, custom loadouts, Leave Match | per connection |
| Instance | `game/instance.rs` | one running world and its members | one task per world |
| Member | `game/mod.rs` (`Member`) | the player's ID table, admission and world state | per player, inside the instance |
| Player | `game/player.rs` | the agent: phase, loadout, faction, inventory, abilities, newest input records | per player |
| World state | `game/practice.rs` | the Practice range: stations, targets, host settings | per world |

The session awaits backend and proxy calls in arrival order and forwards everything else, so an instance never waits for a network call. Every other client event is handled by the instance on arrival.

Each member's ID table lives in the instance, and the instance encodes every message for its recipient with that member's table and build. Incoming messages also refer to that table, so decoding happens there too. This mirrors per-connection package maps in other engines: shared world state, per-recipient encoding.

## Instances

- One task alone owns an instance's state; members reach it only through its input queue. There is no lock on world state.
- A fixed tick (`[Worlds] TickRate`) advances time-driven state: target recovery, ability timers, grenade fuses. Input is handled on arrival, not delayed to the next tick.
- The server stays authoritative for damage, health, ammunition and inventory. The client predicts movement; the server checks it for plausibility.
- `[Worlds] MaxWorlds` limits running instances per process, menus included. A join beyond it is refused.
- Each instance measures its busy time and slowest tick per second; `status` on the admin console and the panel's overview show them.
- A member whose outgoing queue overflows is dropped, which ends only that session. An instance ends when its last member leaves.
- Season 2 and Season 3 players never share an instance until cross-build replication exists.

## Testing

World state is tested by driving `Practice` directly: `tick` and `on_input` at chosen session times. Golden files freeze the bytes each build receives.

## Next steps

1. Several players in one instance. Each member's soldier gets an entity in the other members' views (`instance.rs`), is created there from their `Player` state once both play, receives their relayed input and is removed when they leave (protocol.md, Other players). The relay carries movement, equipment and weapon actions with IDs translated for each receiver, and a changed loadout, faction, character or outfit re-dresses the soldier. Still missing: hits and deaths between players. Joins come from the proxy's signed ticket, never from data the client claims; parties follow verified membership.
2. Shared Practice: `[Practice] PlayersPerWorld` above 1 puts that many players of a build into one Practice instance. It is the first shared world to test step 1; each member still keeps their own range state.
3. Rules as an exchangeable game mode, starting with a simple team mode.
4. Scaling: game servers report their load to the proxy, which spreads new matches over processes or machines.
