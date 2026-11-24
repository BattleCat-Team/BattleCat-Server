# Multiplayer architecture

How the game server hosts worlds and the players in them. Practice worlds can hold several players (`[Practice] PlayersPerWorld`); match players share only their signed match instance. Menus are separate worlds.

## Layers

| Layer | Code | Owns | Lives |
| --- | --- | --- | --- |
| Transport | `keel`, `session.rs` | QUIC connection, streams, handshake, outgoing queue | per connection |
| Connection | `game/connection.rs` | requests that need the backend or proxy first: cosmetics, outfits, custom loadouts, Leave Match | per connection |
| Instance | `game/instance.rs` | one running world and its members | one task per world |
| Member | `game/mod.rs` (`Member`) | the player's ID table, admission and world state | per player, inside the instance |
| Player | `game/player.rs` | the agent: phase, loadout, faction, inventory, abilities, newest input records | per player |
| Gameplay | `game/gameplay.rs` | shared player execution; optional Practice stations or an immutable match plan | per member |
| Match placement | `game/match_world.rs` | signed destination, build-specific loading data, initial team and spawn | per match member |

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

Team membership lives on the world member, independently of Practice, agent respawns, faction and loadout. Gameplay admission assigns new players to the smaller Alpha/Bravo team, with Alpha breaking ties. It counts players still loading, fills vacancies after departures and keeps existing players in place. This is the server's admission policy; the Xbox client supplies the team model and replication, not the original server's balancing algorithm. A later match mode can choose membership using the same world state and synchronization path.

The instance builds WorldInfo after admission, so the local player starts in its assigned team. Late observers receive current membership in player creation. The native teammate list contains the recipient's known allied player agents, excluding the local player; it is refreshed when soldiers appear or leave. Menu worlds remain unassigned. Match rules, team capacities, parties, round roles and team spawn selection are separate from membership.

The loopback commands `team <session> alpha`, `team <session> bravo` and `team <session> none` change membership and immediately synchronize that world. `teamsync <session>` resends the current teams and teammate lists without changing membership, including existing deployed NPCs in each recipient's IDs. Players still loading receive their current assignment at PlayerReady. Repeating an unchanged assignment sends nothing; explicit synchronization still resends it. The panel exposes these actions under Sessions → Players and on the Players page for connected gameplay sessions. These actions preserve equipment, health and ability lifetimes.

## Match preparation

The menu offers the native modes and map pools reconstructed for each build. Practice retains its immediate, signed world assignment. Casual
selections enter a waiting lobby in the proxy; they do not allocate a gameplay
world. Each client build has its own lobbies and catalog in
`data/builds/<build>/matchmaking.json`.

The proxy authenticates the selected participant against the login profile and
matchmaking grant. A game session owns at most one queue membership, tied to its
open matchmaking channel. Closing that channel or socket removes membership.
An expired login or lobby ends the search. `[Matches] LobbyMinutes` bounds lobby
lifetime; `MaxConnections` also bounds queued players and prepared lobbies.
Solo selections can name several advertised modes. Parties and custom-match
requests are not admitted yet.

The panel's Matches page uses the loopback proxy commands `matches`,
`match-create <appBuildId> <mode> <map> <capacity>`,
`match-plan <lobby> <mode> <map> <capacity>` and `match-cancel <lobby>`.
Plans change atomically and retain players; capacity must be even, from 2 to 12,
and cannot fall below current membership or the frozen playlist minimum.
An occupied PvP lobby can be pinned to any compatible pair of its client build;
a map/mode change closes its vote and publishes the chosen map. Capacity-only
edits retain the current ballot and votes. A forced pair outside the original
pool is appended to that lobby's private definition, preserving existing item
indices and the host playlist used by other queues. Automatically created lobbies are removed when their
last member leaves, disconnects or loses its login lease. Host-created lobbies
remain available until cancelled or expired. Plans are runtime state and do not
survive a proxy restart.

PvP lobbies move through waiting, voting and map-selected phases. Reaching the
playlist minimum starts voting automatically; `match-voting <lobby>` lets the
host begin with one player. `[Matches] VotingSeconds` bounds the countdown
(5–120 seconds, default 25). Each current member has one vote; departed votes
are removed. The highest tally wins, with random tie-breaking. If Random wins,
a compatible pair outside the two explicit nominations is selected. A host
can finish early or choose a row with `match-winner <lobby> [candidate]`.
Versus-bots allocation is separate and does not enter this PvP countdown.

The signed admission resolves both the stable backend session and the game
session. A menu connection subscribes to that game session's lobby over the
proxy console; updates enter the instance's bounded input queue and are held
until PlayerReady. Votes use the same verified game session, never a client
supplied identity. The world task performs no network calls. Dropping the
connection closes its subscription; leaving the queue clears its frontend state.

## Match loading

`match-allocation.cjs` freezes the selected plan and current roster before it
publishes any assignment. Each participant receives a private, signed ticket
whose purpose includes the match UUID. The game server resolves the current
placement through the proxy and checks that UUID against the signed ticket.
Teams and team slots follow roster order, alternating Alpha/Bravo; connection
arrival order does not change them. Different match UUIDs never share a world.
Duplicate profiles and joins beyond the frozen capacity are refused.

Once the selected pair has loading data and the playlist minimum is reached,
the proxy allows two seconds for winner publication and sends the native
opcode-3 assignment. `match-start <lobby> force` starts a host test with at least
one player; it still requires a selected, reconstructed map/mode pair. Closing
the old queue channel cannot revoke an already committed match. A new queue
uses a new waiting lobby rather than adding players to a frozen roster.

A logical map ID selects a region of an ubermap. A map's optional `loading`
entry in `data/builds/<build>/matchmaking.json` holds its environment UID,
streaming-tag indices, navigation states and six initial placements per team
and reconstructed mode. Missing loading data is reported in the panel and
prevents an assignment. Season 3 has loading data for all 33 maps
([how it is extracted](assets.md#map-loading-profiles)); Season 2 only for Arena. A pair can start when its map has
team spawns and the mode's required objectives. Playlists, lobby pools and votes use only playable pairs; a preset playlist without one starts disabled, and the
host's lobby editor can still target any compatible pair for lobby and voting tests.

Zone Control (`game/zone_control.rs`) plays two rounds. Alpha attacks first. Roles precede the spawn doors.
Defender doors open at PlayerPreparation, attacker doors at InGame, and later doors open with their phase.
Up to three attackers raise a zone's progress at its authored rate while no defender occupies it. Capturing every
zone in a phase opens the next phase and enables its respawn sectors. Captures extend the round, and objective
activity can keep a round alive in overtime. The second attack has the first team's score or clear time to beat.
See the [Zone Control protocol notes](protocol.md#zone-control).

Escort (`game/escort.rs`) uses the same two-round attack/defend flow. The attackers push the payload NPC along the map's baked spline; defenders at it stop it, and after 20 s without an attacker it rolls back to the last reached checkpoint. Checkpoints hold the payload, add round time, open their gates and move both teams' spawns forward. A reached checkpoint's doors animate open: their interaction carries a 5 s cooldown deadline. Bots treat an unreached checkpoint's doors as walls: no route crosses them and no step enters them. A team's score is the payload's current progress in thousandths, so it falls while the payload rolls back. See the [Escort protocol notes](protocol.md#escort).

Hot Shot (`game/hot_shot.rs`) plays on the 22 arena maps. A killed soldier drops a bounty where they fell; an enemy bounty scores a point for the collector's team, an allied one is denied. The soldier who first holds three points in one life becomes the Hot Shot: their pickups count triple, they drop three bounties and everyone sees them on the minimap until they die. The first team to 125 wins; when time runs out with a Hot Shot whose team does not lead, overtime lasts until that Hot Shot dies or their team leads. Bots go after bounties. See the [Hot Shot protocol notes](protocol.md#hot-shot).

Gameplay reuses equipment, movement, abilities and remote-player replication.
Match players receive their authored spawn in WorldInfo before PlayerReady;
map streaming tags are enabled after WorldInfo and again after PlayerReady,
preserving the default/static tags. Navigation state precedes EnterWorld and
loadout selection. Equipment, faction and character precede native placement
and the prediction rebase, including history replacement. Before match start,
placement finishes separately so the character can hold its weapon during the
countdown; the PvP initial-spawn transition follows when the match is running.
The owner's completion records that transition without granting equipment or
rebasing again. A player choosing after match start enters that transition directly.
Arena supplies an explicit environment time before selection. Gameplay
health snapshots also drive the local HUD instead of client health prediction.
Range stations, reserve-ammunition refill, Practice ability refills
and the range's refill script do not run in matches. Initial faction and character
reports are applied even when the automatic default loadout arrives first.
Loadout/faction changes during selection apply immediately; during play they
wait for respawn. Player damage, health regeneration, deaths, respawns (forced
after the mode's delay, in authored respawn sectors away from enemies), kill
statistics and TDM team scores are server-owned
([protocol.md](protocol.md#player-damage)); native match cooldowns and match
completion are unfinished.

The panel's Match card changes the running match for everyone: `timeleft`
sets its time left and `score <session> <alpha> <bravo>` its team scores; later
kills count on from there. Player actions (health, kill, refill, respawn,
disconnect) work in matches as in Practice; a ban (backend `ban`/`unban`)
also disconnects the player.

The native match roster is independent of rendered soldier agents. It includes
each admitted player, including self, before faction/loadout selection. Each
recipient receives its own entity IDs, authenticated name and profile UUID,
presence and team; changes and departures update that list. WorldInfo and remote
agent creation carry the same names and account identities for UI resolution.

The instance owns one match clock. It waits for the allocated roster to finish
loading, rather than for every available slot, then runs loadout selection,
map intro, player presentation, faction/loadout selection, RoundStart,
PlayerPreparation and InGame. Leaving native loadout selection restores the
physics disabled by WaitingForPlayers. Each mode's optional `rules` entry supplies
the native duration table and score limit. TDM's authored values include ten
seconds each for loadout selection and map intro, 30 seconds of faction selection,
a five-second countdown, ten minutes of play and a 100-point
target. MatchInfo, zeroed team scores and durations precede the active clock;
all loaded members receive clock updates on state transitions and when the timer changes.

The panel lists active matches with teams and each member's loading/ready/playing
state. Game-server reports renew a 60-second lease; loading has a total
120-second deadline. PlayerReady ends that loading deadline, so waiting and
selection do not expire a loaded player's lease. Empty matches retire; failed
loads remain visible briefly.
`match-stop <match>` prepares all current participants' menu handoffs before changing any
assignment. Players may also use Leave Match independently. Neither operation
restarts the server or affects another match.

## Bots

`[Matches] Bots=Weak|Medium|Strong` fills a Season 3 TDM match's open slots with bots (`game/bots/`), and a single player can then start the vote. A bot is a match member without a connection: each tick its brain writes S3 input batches that run through the same gameplay, relay and damage paths as a player's. Looks, names, loadouts and difficulty values (`data/content/bots.json`) follow the original Versus Bots data: allies ("BattleCat Bot n", each in one of the factions' Epic or Legendary outfits, at most two per look and team) fill teams with players, and a team without players gets the six faction heroes ("Robo Kaptan" …) in their own outfits and loadouts, without their blocked ability; the aim, roam and combat logic is a scripted reconstruction of `bhv_bot`. A bot's round stops at the first surface that blocks sight or shots: shot collision lets rounds through soft cover, which only some weapons penetrate. Spawn barriers have no collision, so the active spawn areas' outlines stop a bot's rounds into and out of them, and blasts stop at walls of either kind. A crouched or sliding soldier is lower for a bot (heights scaled by 1.1/1.55, the logged crouched and standing shot origins): it sees, aims at and hits the crouched body, not a standing one's head above cover. A route ends where its walk falls short of a ledge, so a bot mantles and drops only at the ledge itself. A mantle rises along the wall before it steps onto the top, a drop runs past the ledge's lip before it falls, and a ledge reached during a record starts its traversal with the next one, so the body never cuts through the lip. Bots sprint along their routes (state 3, as logged clients do at about 7.5 m/s) and run only for moves under 4 m, until they face their way, while they see their target, or within the weapon's `myShootSprintDelayMS` after a round; they fire only `mySprintShootDelayMS` after their last sprinting record. A bot starting a reload sends the client's own reload report (agent state bit 4 with clip and reserve), from which observers animate it. In objective modes each (re)spawn hands a bot the role its team lacks most (about 40 % objective, 25 % anchor, 20 % flank, 15 % hunt, leaning on its personality): objective bots head for the nearest point their team does not hold unchallenged, anchors hold a spot 12-30 m from it with the objective in sight on their team's side, flankers stage 18-38 m off their own line before moving in, and hunters look for enemies; flankers and hunters within 40 m join the defence of an objective the enemy captures. Combat abilities wait for an enemy the bot sees, saw moments ago or is shot by; scans and cloaks may count enemies it only expects nearby. A mantling bot turns to the wall at once and holds that heading until it stands on top; like a client, it does not fire while it mantles or drops. A bot plans no route while it mantles or drops, since it does not stand where the route would start. Each bot claims its roam goal, and goals near other bots' claims cost more, so bots spread out; in a fight each closes in from its own angle and strafes away from a nearby teammate. Its firing gate measures from the aim it intends, error included, so an imprecise bot fires and misses rather than holding fire. Its rounds leave inside the weapon's hip-fire spread (`combat.json` `hipFire`, from the weapon juice and its parents). The client's spread (`sub_7FF72D897970`) is lerp(`mySpreadMin`, `mySpreadMax`, blend) plus clamp((speed − `myMovementSpreadThreshold`) / `myMovementModifierSpeedCap`, 0, 1) × `myMovementModifier`, all in degrees; the blend grows over `myTimeToMinAccuracyMS` while a round was fired within `mySpreadIncreaseTimeMS` and recovers over `myTimeToMaxAccuracyMS`. How the client draws a round inside the cone is not established: bots treat the angle as the cone's half angle, weighted towards its centre unless the spread is uniform. Bots shoot hitscan rounds from the hip and reload but do not yet use abilities, gadgets, melee, aiming down sights or crouching. They leave when the last player does. Season 2 would need its own input writer (`playerBots` in the build's `matchmaking.json`).

## Testing

World state is tested by driving `Gameplay` directly: `tick` and `on_input` at chosen session times. Golden files freeze the bytes each build receives. Match-allocation tests cover private tickets, atomic failure, timeouts and menu return; instance tests cover isolation and team order.

## Next steps

1. Live-test the remaining Season 3 maps; extract Season 2's loading profiles from its own archives.
2. Complete the TDM loop: killer names, the death screen's respawn countdown and match completion. Parties follow verified membership.
3. Zone Control's round summary. Capture the Flag objectives; Hot Shot's playlist variants; Escort's escort score events, payload interaction and bots; Domination's ranked neutral state, mercy rule and objective XP. Team Elimination's trophy, round banners and lives HUD; the client exit after a round-based match ends.
4. Scaling: game servers report their load to the proxy, which spreads new matches over processes or machines.
