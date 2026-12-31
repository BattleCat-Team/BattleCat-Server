"use strict";
// `!bots +1` and `!bots -1` in a match's chat add and remove bots. The client's Alt+F6 to Alt+F9 send them.
const COMMAND = /^!bots ([+-])(\d{1,3})$/u;

function parseBotCommand(text) {
  const command = COMMAND.exec(text.trim());
  const change = command ? Number(command[1] + command[2]) : 0;
  return change || null;
}

const count = (number, name) => `${number} ${name}${number === 1 ? "" : "s"}`;

function describe({ changed, bots, players, alpha, bravo, teamLimit }) {
  const what = changed > 0 ? `${count(changed, "bot")} added` : changed < 0 ? `${count(-changed, "bot")} removed`
    : bots ? "The server is full" : "There are no bots to remove";
  return `${what}. ${count(bots, "bot")} and ${count(players, "player")} (${alpha} vs ${bravo}, ${bots + players}/${2 * teamLimit}).`;
}

/// Changes the bots of the match that `profile` plays on this server's game server. Resolves to the text for its chat.
function createBotCommands(ask) {
  return async function changeBots(profile, change) {
    try {
      const sessions = await ask("sessions");
      const session = sessions.find(item => item.world === "match" && item.player.profile.toLowerCase() === profile.toLowerCase());
      if (!session) throw Error("this match does not run on this server's game server");
      return describe(await ask(`addbots ${session.id} ${change}`));
    } catch (error) {
      return `The bots did not change: ${error.message}`;
    }
  };
}

module.exports = { parseBotCommand, createBotCommands };
