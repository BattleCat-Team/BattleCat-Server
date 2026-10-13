"use strict";
// messaging service. The hello authenticates the channel and is one-way; Register (opcode 1,
// empty) stays unanswered until its response schema is known.
const { Reader } = require("../wire.cjs");

function handleMessaging(opcode, body, channel, issuedTokens) {
  const r = new Reader(body);
  if (opcode === 0) {
    const token = r.string(1023), remaining = r.number(Number.MAX_SAFE_INTEGER);
    const flags = r.number(), flags2 = r.number();
    r.done();
    const session = issuedTokens.get(token);
    if (!session || session.expires <= Date.now() || !remaining) throw Error("Invalid messaging session");
    channel.messagingSession = session;
    return { event: "messaging-hello-accepted", fields: { remaining, flags, flags2 } };
  }
  if (!channel.messagingSession || channel.messagingSession.expires <= Date.now())
    throw Error("Messaging channel is unauthenticated");
  if (opcode === 1) {
    r.done();
    return { event: "messaging-register-pending", fields: {} };
  }
  return { event: "messaging-operation-pending", fields: { opcode, bytes: body.length } };
}

module.exports = { handleMessaging };
