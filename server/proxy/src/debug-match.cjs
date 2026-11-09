"use strict";
const { serverPlayTokenResponse } = require("./services/group.cjs");

// Uses the authenticated group handoff also used by return-to-menu. No fabricated login tickets.
function debugMatch(state, build, mode, map, profiles) {
  if (!profiles.length || profiles.length > 12 || new Set(profiles).size !== profiles.length)
    throw Error("Supply one to twelve distinct profiles");
  const channels = profiles.map(profile => {
    const channel = [...state.groupChannels].findLast(c => c.playTokenRequest &&
      c.groupSession.expires > Date.now() && c.groupSession.claims.profileId === profile &&
      c.groupSession.claims.appBuildId === build);
    if (!channel) throw Error(`No authenticated group channel for ${profile}`);
    const game = channel.groupSession.claims.gameSessionId;
    if (state.matches.has(game) || state.matchmaking.members.has(game)) throw Error("Player is already assigned or queued");
    return channel;
  });
  const maker = state.matchmaking;
  const lobby = maker.create(build, mode, map, Math.max(2, Math.ceil(profiles.length / 2) * 2));
  try {
    lobby.playlist = { name: "MCP debug match" };
    lobby.ballot.pin(lobby.ballot.choices[0]);
    for (const channel of channels) {
      const session = channel.groupSession, claims = session.claims;
      lobby.members.set(claims.gameSessionId, { gameSession: claims.gameSessionId, profile: claims.profileId,
        name: claims.nameOnPlatform, authentication: channel.groupToken,
        channel: { push() {
          const match = state.matches.get(claims.gameSessionId);
          const request = channel.playTokenRequest;
          channel.push(serverPlayTokenResponse(request, request.subarray(0, 16), match.endpoint, match));
        } } });
    }
    return state.allocations.start(lobby.id, true);
  } catch (error) {
    maker.lobbies.delete(lobby.id);
    throw error;
  }
}

module.exports = { debugMatch };
