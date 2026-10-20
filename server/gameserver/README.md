# Game server and Practice sessions

## Current behavior

One Rust game-server process accepts multiple clients, with a listener for each
supported build. The backend handles authentication and menu data. The proxy
assigns a solo Practice join to the game server using a signed ticket.

Each connection creates its own `Game`, `Practice`, ID table and event queue in
`src/session.rs`. Inventory, ammunition and supported action confirmations belong
to that connection. There is no shared match simulation, remote-player spawn or
broadcast of player state to other connections. Two clients using different
profiles therefore do not see one another in Practice.

The native `practice_zone` instance name identifies the destination type; it does
not establish a common simulated world. The proxy currently accepts only solo
Practice requests. Its group service does not yet provide verified multiplayer
party membership.

## Required hosting policy

Practice must use this policy when shared matches are implemented:

- **Private (default):** a solo player gets a separate match/world. Players joining
  as a verified party share one private match/world. Unrelated players do not join
  it, even when they use the same game-server process.
- **Global (host option):** players join a common Practice match/world on that host,
  including players outside their party.

The host must select the policy in the server's `[Practice]` configuration. This
option is a requirement for the multiplayer implementation; it is not an available
runtime setting yet. Do not add a switch that only changes an assignment label
while clients still receive independent worlds.

Keep Season 2 and Season 3 worlds separate in both modes until cross-build
replication is implemented and verified. The hosting policy alone must not imply
cross-season compatibility.

## Shared-match implementation

Match ownership must be separate from connection ownership. A match owns its
players, authoritative world state and session lifetime; each connection keeps its
transport, authentication, client-build codec and ID table. One process can host
several such matches.

Assign joins to a match using verified profile/party membership. A party ID
claimed by a client, or the current local placeholder party ID, is not sufficient
proof that two players belong together. Signed admission must bind a player to the
assigned match.

Players need distinct actor and inventory instance IDs within a shared match.
Replicate their creation, appearance, equipment, movement and supported actions to
the other members. Encode outgoing events against each recipient's ID table and
build; forwarding raw packets between connections is not sufficient. Shared
projectiles, damage, targets and station state need authoritative match state too.

Validate the hosting policy with two independent profiles, two members of a
verified party and an unrelated third player. Check private isolation, party
sharing, global sharing, disconnect/rejoin and build separation before advertising
the host setting as functional.
