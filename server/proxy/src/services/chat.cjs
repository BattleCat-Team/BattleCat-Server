"use strict";
// Native chat RPC. Match placement owns channel membership and sender identity.
const { Reader, packet, string, varint } = require("../wire.cjs");

// The native GUID formatter omits the separator after the fourth group.
const ROOM = /^system_(pvpAll|pvp[A-B]|qc[A-B])_([0-9a-f]{8}(?:-[0-9a-f]{4}){3}-?[0-9a-f]{12})$/iu;
/// Chat bans from this moment on have no end (year 9999, `CHAT_BAN_FOREVER` of the backend).
const FOREVER = 253402300799;
const MAX_TEXT_BYTES = 255;
const MAX_ATTACHMENTS = 10;

function grant(reader) {
  const token = reader.string(0x8000);
  const remaining = reader.number(Number.MAX_SAFE_INTEGER);
  reader.number();
  reader.number();
  return { token, remaining };
}

function attachments(reader) {
  const count = reader.number(MAX_ATTACHMENTS);
  const values = [];
  for (let i = 0; i < count; i++) {
    const type = reader.number(0xffff), version = reader.number(0xffff);
    const payload = reader.bytes(reader.number(2047));
    values.push(Buffer.concat([varint(type), varint(version), varint(payload.length), payload]));
  }
  return Buffer.concat([varint(count), ...values]);
}

// Message 3 is the native channel broadcast, decoded by 2fb4b20.
function message(name, session, text, display, extra, data) {
  const { userId, profileId, nameOnPlatform } = session.claims;
  return packet(3, Buffer.concat([
    string(text), string(display), string(extra),
    string(nameOnPlatform), string(""), string(name),
    varint(2), string(userId), string(profileId), varint(0), data,
  ]));
}

function banNotice(until) {
  return until >= FOREVER ? "You are banned from chat."
    : `You are banned from chat until ${new Date(until * 1000).toISOString().slice(0, 16).replace("T", " ")} UTC.`;
}

class Chat {
  constructor({ issuedTokens, matches, clock = Date.now, logChat, bannedUntil = () => 0 }) {
    this.issuedTokens = issuedTokens;
    this.matches = matches;
    this.clock = clock;
    this.logChat = logChat;
    this.bannedUntil = bannedUntil;
    this.rooms = new Map();
  }

  authenticate(channel, reader) {
    const lease = grant(reader);
    reader.number(1);
    const session = (channel.tokens ?? this.issuedTokens).get(lease.token);
    if (!lease.remaining || !session || session.expires <= this.clock()) throw Error("Invalid chat session");
    if (channel.chatSession && channel.chatSession !== session &&
        (channel.chatSession.claims.gameSessionId !== session.claims.gameSessionId ||
         channel.chatSession.claims.userId !== session.claims.userId)) throw Error("Chat session identity changed");
    channel.chatSession = session;
    return session;
  }

  permits(session, name) {
    const room = ROOM.exec(name);
    const placement = this.matches.get(session.claims.gameSessionId);
    if (session.expires <= this.clock() || !room || !placement?.match || placement.expires <= this.clock() ||
        placement.profile !== session.claims.profileId ||
        room[2].replaceAll("-", "").toLowerCase() !== placement.match.id.replaceAll("-", "").toLowerCase()) return false;
    return room[1] === "pvpAll" || room[1].endsWith(placement.match.team === 0 ? "A" : "B");
  }

  leave(channel, name) {
    channel.chatRooms?.delete(name);
    const members = this.rooms.get(name);
    members?.delete(channel);
    if (members?.size === 0) this.rooms.delete(name);
  }

  close(channel) {
    for (const name of [...(channel.chatRooms ?? [])]) this.leave(channel, name);
  }

  handle(opcode, body, channel) {
    const reader = new Reader(body);
    if (opcode === 0) {
      const name = reader.string(63);
      const session = this.authenticate(channel, reader);
      reader.done();
      // A world change can race a native subscription. Reject it on the shared connection.
      if (!this.permits(session, name)) {
        this.leave(channel, name);
        return { event: "chat-subscription-denied", fields: { profile: session.claims.profileId, room: name } };
      }
      channel.chatRooms ??= new Set();
      if (channel.chatRooms.size >= 3 && !channel.chatRooms.has(name)) throw Error("Chat subscription limit");
      const members = this.rooms.get(name) ?? new Set();
      channel.chatRooms.add(name);
      members.add(channel);
      this.rooms.set(name, members);
      return { event: "chat-joined", fields: { profile: session.claims.profileId, room: name } };
    }
    if (opcode === 1) {
      const name = reader.string(63);
      reader.done();
      this.leave(channel, name);
      return { event: "chat-left", fields: { room: name } };
    }
    if (opcode === 4) {
      this.authenticate(channel, reader);
      reader.done();
      return { event: "chat-session-renewed", fields: {} };
    }
    if (opcode !== 2) throw Error("Unsupported chat operation");

    const name = reader.string(63);
    const text = reader.string(MAX_TEXT_BYTES);
    const display = reader.string(MAX_TEXT_BYTES);
    const extra = reader.string(7);
    const data = attachments(reader);
    reader.done();
    const session = channel.chatSession;
    if (!session) throw Error("Chat channel is unauthenticated");
    if (!text.length || [text, display, extra].some(value => value.includes("\0"))) throw Error("Invalid chat message");
    if (!channel.chatRooms?.has(name) || !this.permits(session, name)) {
      this.leave(channel, name);
      return { event: "chat-publication-denied", fields: { profile: session.claims.profileId, room: name } };
    }
    const now = this.clock();
    if (now < (channel.chatNextMessage ?? 0)) return { event: "chat-rate-limited", fields: {} };
    channel.chatNextMessage = now + 250;
    const { profileId, nameOnPlatform } = session.claims;
    const until = this.bannedUntil(profileId);
    if (until) {
      // Only the sender learns of the ban, as a line in their own chat.
      const notice = banNotice(until);
      channel.push(message(name, session, notice, notice, "", varint(0)));
      this.logChat?.({ room: name, profile: profileId, player: nameOnPlatform, recipients: 0, text, blocked: true });
      return { event: "chat-banned", fields: { profile: profileId, room: name } };
    }
    const response = message(name, session, text, display, extra, data);
    let recipients = 0;
    for (const peer of [...(this.rooms.get(name) ?? [])]) {
      if (!this.permits(peer.chatSession, name)) {
        this.leave(peer, name);
        continue;
      }
      peer.push(response);
      recipients++;
    }
    this.logChat?.({ room: name, profile: profileId, player: nameOnPlatform, recipients, text });
    return { event: "chat-published", fields: { profile: profileId, room: name, recipients, bytes: Buffer.byteLength(text) } };
  }
}

module.exports = { Chat };
