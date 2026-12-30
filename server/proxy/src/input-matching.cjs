"use strict";
// Input-based matchmaking (server.ini [Matches] InputMatchmaking): players who chose "same input" only meet their own.

/// What a search says about its player's input device, or a party's. A party that disagrees, or whose leader does not
/// ask for the same input, reports no common device.
function searchInput([sameInput, gamepad, mixed]) {
  return { device: mixed ? "mixed" : gamepad ? "gamepad" : "mouse", sameInput: Boolean(sameInput) && !mixed };
}

/// Whether these players may share a match. A player without an input takes anyone and is taken by anyone.
function inputsAgree(players) {
  const known = players.map(player => player.input).filter(Boolean);
  const wanted = known.find(input => input.sameInput)?.device;
  return !wanted || known.every(input => input.device === wanted);
}

module.exports = { searchInput, inputsAgree };
