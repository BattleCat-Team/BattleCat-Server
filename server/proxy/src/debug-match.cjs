"use strict";
const { playerHandoff } = require("./services/group.cjs");

// Uses the authenticated group handoff also used by return-to-menu. No fabricated login tickets.
async function debugMatch(state, build, mode, map, profiles) {
  if (!profiles.length || profiles.length > 12 || new Set(profiles).size !== profiles.length)
    throw Error("Supply one to twelve distinct profiles");
  const players = profiles.map(profile => {
    const handoff = playerHandoff(state.groupChannels, profile, build);
    if (!handoff) throw Error(`No authenticated group channel for ${profile}`);
    const game = handoff.authentication.claims.gameSessionId;
    if (state.matches.has(game) || state.matchmaking.members.has(game)) throw Error("Player is already assigned or queued");
    return handoff;
  });
  const maker = state.matchmaking;
  const lobby = maker.create(build, mode, map, Math.max(2, Math.ceil(profiles.length / 2) * 2));
  try {
    lobby.playlist = { name: "MCP debug match" };
    lobby.ballot.pin(lobby.ballot.choices[0]);
    for (const follower of players) {
      const claims = follower.authentication.claims;
      lobby.members.set(claims.gameSessionId, { gameSession: claims.gameSessionId, profile: claims.profileId,
        name: claims.nameOnPlatform, authentication: follower.authenticationToken, channel: { push() {} }, follower });
    }
    return await state.allocations.startHosted(lobby.id, true);
  } catch (error) {
    maker.lobbies.delete(lobby.id);
    throw error;
  }
}

module.exports = { debugMatch };
