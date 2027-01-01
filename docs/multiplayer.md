# Multiplayer

How the game server hosts worlds and the players in them. Menus are separate worlds; Practice worlds can hold several players (`[Practice] PlayersPerWorld`); match players share only their signed match instance.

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

The session awaits backend and proxy calls in arrival order and forwards everything else, so an instance never waits for a network call. Each member's ID table lives in the instance, which encodes and decodes every message with that member's table and build: shared world state, per-recipient encoding.

## Instances

- One task owns an instance's state; members reach it only through its input queue. There is no lock on world state.
- A fixed tick (`[Worlds] TickRate`) advances time-driven state such as ability timers and grenade fuses. Input is handled on arrival.
- The server is authoritative for damage, health, ammunition and inventory. The client predicts movement; the server checks it for plausibility.
- `player-conduct` in the game server's log sums up how a player fired and moved when they leave a match: rounds against those the weapon's cadence allows, two-second average speeds, rounds fired without ammunition, time without ground below, climbs without ground and moves through walls. It shows cheats that stay below the plausibility limits. What stands out becomes a flag with its numbers (`Conduct::flags`), shown on the panel's live scoreboard and kept in the backend's `player_flags`; no flag blocks or bans anyone.
- `[AntiCheat] NoclipLock` acts on what no honest soldier can do: rising 12 m without ground (jump pads and vines reached 6 m in recorded matches) or crossing solid walls at three places within ten seconds. `Block` refuses that player's damage for five seconds; `Log`, the default, only writes `noclip-lock` and `noclip-damage` and counts the hits. Time without ground is no sign, as honest players stay above gaps in the collision for over ten seconds. Spawn barriers, doors, panes, cloth, ladders, teleports and placements do not count.
- A chat ban (panel, or `chat-ban <profile> <hours>`, 0 for no end, and `chat-unban <profile>` in the backend console) is kept with the account. The proxy drops the player's messages, Quick Chat included, tells only them, and logs the attempts. `chat-log <profile>` in the proxy console and the panel's Players page show what a player wrote; the logs are in `logs/chat`. Community nodes do not receive chat bans.
- `[Worlds] MaxWorlds` limits running instances per process, menus included.
- Each instance measures its busy time and slowest tick per second; the admin console's `status` and the panel show them.
- A member whose outgoing queue overflows is dropped. An instance ends when its last member leaves.
- Season 2 and Season 3 players never share an instance.

## Teams

Team membership belongs to the world member, independently of respawns, faction and loadout. Admission puts a new player into the smaller of Alpha and Bravo (Alpha on a tie), counting players still loading. This balancing is ours; the client only supplies the team model and replication. Match placement assigns teams from the roster instead.

WorldInfo is built after admission, so the player starts in their team. Late observers receive membership with player creation. The native teammate list holds the recipient's known allies, excluding themselves. Menu worlds have no teams.

Console commands: `team <session> alpha|bravo|none` changes membership and synchronizes the world at once; `teamsync <session>` resends teams and teammate lists. Both keep equipment, health and abilities. The panel offers them on its player pages.

## Matchmaking

Each build's modes, maps and playlists are in `data/builds/<build>/matchmaking.json`. Practice gets an immediate signed world assignment; other selections enter a waiting lobby in the proxy.

- The proxy authenticates the participant against the login profile and matchmaking grant. A game session has at most one queue membership, tied to its open matchmaking channel; closing the channel leaves the queue.
- `[Matches] LobbyMinutes` bounds a lobby's lifetime; `MaxConnections` also bounds queued players. Solo players can select several modes. Parties and custom matches are not admitted yet.
- PvP lobbies move through waiting, voting and map-selected phases. A lobby with the playlist minimum waits `[Matches] PlayerWaitSeconds` (2-120, default 30) for more players, or 2 seconds once full. Then voting starts and lasts `[Matches] VotingSeconds` (5-120, default 25). Each member has one vote; the highest tally wins with random tie-breaking, and Random picks a compatible pair outside the two nominations.
- Votes and lobby updates use the verified game session, never a client-supplied identity. Updates enter the instance's input queue and are held until PlayerReady.

With `[Logging] MatchRecordingsMB` set, matches are recorded to `logs/recordings`. The panel lists them under **Matches → Recordings** and per player on **Players**; its Watch buttons open them in the replay viewer at `XD_REPLAY_VIEWER`.

The panel's Matches page uses the proxy console:

| Command | Effect |
| --- | --- |
| `matches` | List lobbies and matches |
| `match-create <appBuildId> <mode> <map> <capacity>` | Create a lobby |
| `match-plan <lobby> <mode> <map> <capacity>` | Change a lobby's plan; capacity is even, 2-12, and not below its members or the playlist minimum |
| `match-voting <lobby>` | Start voting, even with one player |
| `match-winner <lobby> [candidate]` | End voting early or choose a row |
| `match-start <lobby> force` | Start with at least one player |
| `match-stop <match>` | Send every participant back to the menu |
| `match-cancel <lobby>` | Remove a lobby |

A forced map/mode outside the lobby's pool is appended to that lobby's own definition. Automatic lobbies close when their last member leaves; host-created ones stay until cancelled or expired. Plans do not survive a proxy restart.

## Match loading

`match-allocation.cjs` freezes the plan and roster before publishing any assignment. Each participant receives a private signed ticket naming the match UUID; the game server checks it against the proxy's placement. Teams and slots follow roster order, alternating Alpha and Bravo. Different match UUIDs never share a world; duplicate profiles and joins beyond capacity are refused.

Once a map is selected and the playlist minimum is reached, the proxy waits two seconds and sends the native opcode-3 assignment. A committed match cannot be revoked by closing the queue channel.

A logical map ID selects a region of a shared world. A map's `loading` entry holds its environment UID, streaming tags, navigation state and six initial placements per team and mode ([how it is extracted](assets.md#map-loading-profiles)). Season 3 has loading data for all 33 maps, Season 2 only for Arena. A pair is playable when its map has team spawns and the mode's objectives; playlists and votes use only playable pairs, while the host's lobby editor can target any pair.

The client's loading sequence:

1. WorldInfo with the authored spawn, then the map's streaming tags (again after PlayerReady).
2. Navigation state, then EnterWorld and loadout selection.
3. Equipment, faction and character, then native placement and the prediction rebase.
4. Before match start, placement finishes separately so the soldier holds its weapon during the countdown; the PvP initial-spawn transition follows once the match runs.

Loadout and faction changes apply at once during selection and at the next respawn during play. Health snapshots drive the local HUD. Range stations and Practice refills do not run in matches.

## Match flow

The instance owns one match clock. It waits for the allocated roster to finish loading, then runs loadout selection, map intro, player presentation, faction selection, RoundStart, PlayerPreparation and InGame. Each mode's `rules` entry supplies the duration table and score limit (TDM: 10 s selection, 10 s intro, 30 s faction selection, 5 s countdown, 10 min play, 100 points).

Damage, regeneration, deaths, respawns (after the mode's delay, in one of the authored respawn sectors that the game's own presets rate safe (`respawnPresets` and `respawnSettings` in `matchmaking.json`), keeping 40 m from every living enemy where the map has such a point, else 30 or 20 m (a server rule); a player joining a running match is placed the same way), kill statistics and team scores are server-owned ([protocol](protocol.md#player-damage)).

The native roster lists every admitted player, including the recipient, before faction selection, with their name, profile UUID, presence and team.

Leases: game-server reports renew a 60-second lease; loading has a 120-second deadline, which PlayerReady ends. Empty matches retire.

The panel's Match card sets the time left (`timeleft`) and scores (`score <session> <alpha> <bravo>`). Player actions (health, kill, refill, respawn, disconnect) work as in Practice; a ban also disconnects.

## Game modes

**Zone Control** (`game/zone_control.rs`) plays two rounds; Alpha attacks first. Defender doors open at PlayerPreparation, attacker doors at InGame, later doors with their phase. Up to three attackers raise a zone's progress at its authored rate while no defender stands in it. Capturing every zone of a phase opens the next and its respawn sectors. Captures extend the round, and objective activity can hold it in overtime. The second attack has the first team's score or time to beat. See the [protocol notes](protocol.md#zone-control).

**Escort** (`game/escort.rs`) uses the same two-round flow. Attackers push the payload along the map's baked spline; defenders at it stop it, and after 10 s without an attacker it powers down and 20 s later rolls back at 0.5 m/s to the last checkpoint. A checkpoint holds the payload, adds round time, opens its doors (a 5 s client animation) and moves both teams' spawns forward. The score is the payload's progress in thousandths, so it falls while the payload rolls back. Three bots of each team play the payload itself, spread around it, the defenders only while attackers push it; the others screen ahead or play their roles. The payload blocks bots' steps, sight and shots but not players' shots, which pass through it on the client. See the [protocol notes](protocol.md#escort).

**Hot Shot** (`game/hot_shot.rs`) plays on the 22 arena maps. A killed soldier drops a bounty; collecting an enemy's scores, an ally's denies it. Whoever holds three points in one life becomes the Hot Shot: their pickups count triple, they drop three bounties and everyone sees them on the minimap. The first team to 125 wins; if time runs out while a Hot Shot's team trails, overtime lasts until that Hot Shot dies or their team leads. See the [protocol notes](protocol.md#hot-shot).

## Bots

`[Matches] Bots=Weak|Medium|Strong|Random` fills open Season 3 match slots with bots (`game/bots/`), and a single player can then start the vote. A bot is a match member without a connection: each tick its brain writes Season 3 input records that run through the same gameplay, relay and damage paths as a player's. They leave when the last player does. Season 2 would need its own input writer.

**Looks.** Names, looks, loadouts and difficulty (`data/content/bots.json`) follow the original Versus Bots data. Allies (`[BOT] <name>`) wear the factions' Epic or Legendary outfits, at most two per look and team. A team without players gets the six faction heroes ("Robo Kaptan" …) with their own loadouts, minus their blocked ability. The behaviour is a scripted reconstruction of `bhv_bot`.

**Roles.** Each (re)spawn gives a bot the role its team lacks most, leaning on its personality:

| Role | Share | Behaviour |
| --- | --- | --- |
| Objective | 40 % | Heads for the nearest point its team does not hold unchallenged |
| Anchor | 25 % | Holds a spot 12-30 m from the objective with it in sight |
| Flank | 20 % | Stages 18-38 m off its own line, then moves in |
| Hunt | 15 % | Looks for enemies anywhere |

Flankers and hunters within 40 m defend an objective the enemy captures. Without objectives (Team Deathmatch) an Objective bot patrols, an Anchor holds 12-30 m from the enemy nearest its team, facing it, and a Flank bot stages off its line to a random enemy before closing on it; every roaming route avoids the ground cells its teammates' routes cross. Bots claim their roam goals and avoid each other's claims, so they spread out; in a fight each closes in from its own angle.

**Movement.**

- Bots sprint along their routes (state 3, about 7.5 m/s, as logged clients do) and run for moves under 4 m, until they face their way, while they see their target and within the weapon's `myShootSprintDelayMS` after a round.
- They climb only over the navigation mesh's mantle links (up to 2.15 m) and drop off any ledge. A route ends where its walk falls short of a ledge, so the traversal starts at the ledge itself; a mantle rises along the wall before stepping on top, a drop runs past the lip before falling.
- A mantling bot faces the wall until it stands on top and, like a client, does not fire or plan a route while it mantles or drops.
- Bots wait for jumps, slides and ledge traversal to finish before raising Blitz Shield. While it is raised, they route around mantles and cannot jump or slide.
- Records keep exact 16 ms spacing whatever the server tick's timing, so observers do not extrapolate and correct.
- Escort's unreached checkpoint doors are walls: no route crosses them, and goals behind them are not chosen. The doors are Escort's alone: Zone Control and the other modes on its maps have them open, to bullets too. `closedDoorways` names doors that never open although the navigation mesh runs through them (Daytona, beside checkpoint 2).
- Only the navigation mesh and those zones say where a bot walks. The baked collision must not veto a step: it keeps every spawn door shut and its stairs stand above the mesh, so bots plan the same way into them for ever.
- A climb normally leads no higher than the goal. When that finds no way, the search also goes up over a walkway and down again, as out of Zoo's first defender spawn.
- In Escort and Zone Control, goals and targets lie within 45 m of an objective (`OBJECTIVE_LEASH`).
- A bot that makes no progress for 2.5 s drops its goal; after 4 s the server logs one `bot-stuck` event with the place, role and reason (`zone`, `no-route` or `no-progress`).

**Sight and shots.**

- A bot's round stops at the first surface that blocks sight or shots; shot collision lets rounds through soft cover. Spawn barriers have no collision, so the active spawn areas' outlines stop a bot's rounds into and out of them, and blasts need clear lines of both kinds. Sight passes the barriers' doorways (`spawnDoorways`) once their area is in use, though the bake keeps the doors shut; bots see through them and hold fire. Players' rounds, blades, grenade launchers, turrets and the Stolas (`Query::Round`) leave a spawn area through its doorways but do not enter it, as on the client; an area not in use yet is shut both ways.
- A crouched or sliding soldier is lower (heights scaled by 1.1/1.55, the logged crouched and standing shot origins), so a bot aims at the crouched body.
- Bots fire `mySprintShootDelayMS` after their last sprinting record. The firing gate measures from the intended aim, error included, so an imprecise bot fires and misses rather than holding fire.
- Rounds leave inside the weapon's hip-fire spread (`combat.json` `hipFire`). The client's spread (`sub_7FF72D897970`) is lerp(`mySpreadMin`, `mySpreadMax`, blend) + clamp((speed − `myMovementSpreadThreshold`) / `myMovementModifierSpeedCap`, 0, 1) × `myMovementModifier`, in degrees; the blend grows over `myTimeToMinAccuracyMS` while a round was fired within `mySpreadIncreaseTimeMS` and recovers over `myTimeToMaxAccuracyMS`. How the client draws a round inside the cone is not established: bots treat the angle as the half angle, weighted toward the centre unless the spread is uniform.
- A reloading bot sends the client's own reload report (agent state bit 4 with clip and reserve), from which observers animate it.
- A newly seen enemy is noticed after the profile's perception delay and fired at after its reaction plus a hesitation that cautious personalities draw out; a fought enemy back in sight after 300 ms needs the reacquire delay again. Turning follows the profile's spring, damper and top angular velocity.
- Bots with a melee (a raised shield, the Assassins' special melee) swing only at a target that has been in view without a break for 2.0/1.6/1.2 s (Weak/Medium/Strong), within 1.6 m, 1.2 m of height and 18°/22°/26° of the bot's facing. Everyone sees the swing; it hits 230 ms after it starts, if the target is still within 2 m.
- Abilities used from the body, such as Firebomb, start with the same gesture as a player's. Firebomb goes off 600 ms after it.
- Combat abilities wait for an enemy the bot sees, saw moments ago or is shot by; scans and cloaks may count enemies it only expects nearby.

- At most two bots shoot at one player at a time. A bot counts for 1.4 s after its last round; the others hold their fire or turn to another enemy they see. Bots do not limit themselves against bots, and abilities and melee do not count.
- A shotgun blast's centre lands up to 0.85-0.95 m off up close (`SHOTGUN_CLOSE_SLIP`), which halves the blasts that kill a healthy player outright. A marksman round that strays above its aim point keeps half of that rise, so fewer strays end in the head.

**Balance.** With `Bots=Random`, each team's mix of difficulties offsets the other team's players and their ratings, within two limits: no team of several bots is all weak or all strong, and the average bots of the teams are at most one difficulty apart. A very strong player's team therefore stays somewhat stronger. `battlecat-gameserver simulate` prints kills and deaths by difficulty, which `TIER_RATINGS` follow.

**Kits.** In modes with rounds, a loadout or faction chosen during the preparation of any round applies at once; one chosen while the round runs applies from the next.

Bots shoot hitscan rounds from the hip; they do not aim down sights.

## Testing

World state is tested by driving `Gameplay` directly: `tick` and `on_input` at chosen session times. Golden files freeze the bytes each build receives. Match-allocation tests cover private tickets, atomic failure, timeouts and menu return; instance tests cover isolation and team order. `battlecat-gameserver simulate <map> <mode>` plays whole bot matches offline.

## Next steps

1. Season 2 loading profiles for the remaining maps.
2. Season 2's death screen countdown and emoji reactions.
3. Capture the Flag; Hot Shot's playlist variants; Zone Control's round summary; Escort score events and payload interaction; Domination's neutral state, mercy rule and objective XP; Team Elimination's trophy, round banners and lives HUD; the client exit after a round-based match.
4. Scaling: game servers report their load to the proxy, which spreads matches over processes or machines.

## Friends and parties

Open **Social** in the BattleCat launcher to search for another player on the selected server. The recipient accepts under **Friend requests**. Once both players are in the same game version, the party leader can send a separate invitation. The recipient joins under **Party invites**. The party roster lists its leader and gives the leader controls to promote or remove a member.

To queue together, only the party leader chooses a playlist in the game's **Play** menu; a follower's own search is rejected. The proxy reserves seats for the whole party at once and later moves each follower into the match through their open group channel. Closing the leader's search, changing the roster or losing a follower releases the group's reservation. The allocator assigns the party to the same team and issues an individual ticket to each player.

Friendships and pending friend requests are stored on the server. Party membership and pending party invites are held for the life of the backend process. Presence comes from game-server session checks and expires after 90 seconds without a check. A disconnected leader is succeeded by the first remaining member in roster order.

Party Management's **Invite to Party** opens the UPC runtime's Social panel (player search, requests, invitations, roster controls), drawn into the game's Direct3D 11 frame; the game re-enables its buttons on overlay event 2001. The launcher's Social panel offers the same actions. Native social notifications, the native party roster and automatic follower queueing still require client protocol verification.
