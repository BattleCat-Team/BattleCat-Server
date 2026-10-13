"use strict";
const { Reader, varint, packet } = require("./local-proxy-auth.cjs");

// Shared hello precedes Register: token, remaining seconds and two uint flags.
function handleMessaging(opcode, body, channel, issuedTokens) {
  const r = new Reader(body);
  if (opcode === 0) {
    const token = r.string(1023),
      remaining = r.number(Number.MAX_SAFE_INTEGER);
    const flags = r.number(),
      flags2 = r.number();
    r.done();
    const session = issuedTokens.get(token);
    if (!session || session.expires <= Date.now() || !remaining)
      throw Error("Invalid messaging session");
    channel.messagingSession = session;
    return {
      event: "messaging-hello-replied",
      fields: { remaining, flags, flags2 },
      response:
        process.env.XD_LOCAL_MESSAGING_HELLO_REPLY === "0"
          ? undefined
          : packet(1, varint(0)),
    };
  }
  if (
    !channel.messagingSession ||
    channel.messagingSession.expires <= Date.now()
  )
    throw Error("Messaging channel is unauthenticated");
  if (opcode === 1) {
    r.done();
    return {
      event: "messaging-registered",
      fields: {},
      response:
        process.env.XD_LOCAL_MESSAGING_REGISTER_REPLY === "0"
          ? undefined
          : packet(2, varint(0)),
    };
  }
  return {
    event: "messaging-operation-pending",
    fields: { opcode, bytes: body.length },
  };
}
module.exports = { handleMessaging };
