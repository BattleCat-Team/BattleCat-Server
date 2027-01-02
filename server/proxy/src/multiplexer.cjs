"use strict";
// LZ4-framed proxy messages with service channels inside the main connection.
const { Reader, varint, string, packet, splitFrames } = require("./wire.cjs");
const { lz4Literal, lz4Decode } = require("./lz4.cjs");
const { parseLogin, authResponse } = require("./services/auth.cjs");
const { handleProfile } = require("./services/profile.cjs");
const { handleProfileCache } = require("./services/profile-cache.cjs");
const { scheduleGroupRequest } = require("./services/group.cjs");
const { handleMessaging } = require("./services/messaging.cjs");
const { handleServerList } = require("./services/server-list.cjs");
const { handleMatch } = require("./services/match.cjs");
const { LoginTokens } = require("./login-tokens.cjs");

const MESSAGE = Object.freeze({
  open: 0, openResult: 1, close: 2, data: 3, announce: 5, routingPolicy: 7, keepAlive: 9, keepAliveReply: 10,
});
const PING = Object.freeze({ ready: 0, request: 1, reply: 2 });

/// Bootstrap auth selects its process GUID from the REST connection profile.
const AUTH_PROCESS_GUID = "c0d3c0d3-c0d3-c0d3-c0d3-c0d3c0d3c0d3";
/// Announced services carry a process GUID; one process hosts all but auth.
const SERVICE_PROCESS_GUID = "c0d3c0d3-c0d3-c0d3-c0d3-000000000001";
/// The client leaves the three group channels of every world change open for its whole login session.
const MAX_CHANNELS = 256;
const MAX_CHANNEL_DATA = 65536;
const MAX_MESSAGE = MAX_CHANNEL_DATA + 16;
const BLOCK_LENGTH_MASK = 0x1fff;

const SERVICES = Object.freeze(["auth", "profile_client", "profile_cache_front", "messaging", "pvp_match", "group", "server_list", "chat"]);
const serviceName = (name) => (name === "profile_client" ? "revival-local-profile" : `revival-local-${name}`);

function announcement(name) {
  const processGuid = name === "auth" ? AUTH_PROCESS_GUID : SERVICE_PROCESS_GUID;
  return packet(MESSAGE.announce, Buffer.concat([
    string(serviceName(name)), varint(2), string("type"), string(name), string("process_guid"), string(processGuid),
  ]));
}

/// Service handlers: (opcode, body, channel, context) -> { event, fields, response? }.
const HANDLERS = Object.freeze({
  chat: (opcode, body, channel, { state }) => state.chat.handle(opcode, body, channel),
  auth(opcode, body, channel, { settings, authority, state, address }) {
    if (opcode !== 0) return undefined;
    const login = parseLogin(body, authority.verify);
    // Tokens stay cached until the backend session expires (up to 24h), so allow far more unique
    // daily logins than concurrent TCP connections while keeping authResponse's upper bound (40000).
    const tokenLimit = Math.min(40000, Math.max(settings.maxConnections * 16, 16384));
    const response = authResponse(login, state.issuedTokens, settings.matchKey, tokenLimit, authority.verify, address);
    return { event: "local-auth-replied", fields: { authenticationMode: settings.authMode, bytes: response.length }, response };
  },
  profile_client: (opcode, body, channel, { state }) => handleProfile(opcode, body, channel, channel.tokens),
  profile_cache_front: (opcode, body, channel, { state }) => handleProfileCache(opcode, body, channel, channel.tokens,
    { channels: state.profileChannels, groupData: state.groupData }),
  messaging: (opcode, body, channel, { state }) => handleMessaging(opcode, body, channel, channel.tokens),
  server_list: (opcode, body, channel, { settings, state }) =>
    handleServerList(opcode, body, channel, channel.tokens, { key: settings.matchKey, gameServer: settings.gameServer, matches: state.matches }),
  pvp_match: (opcode, body, channel, { settings, state }) =>
    handleMatch(opcode, body, channel, channel.tokens, { key: settings.matchKey, gameServer: settings.gameServer,
      matches: state.matches, practiceSessionMs: settings.practiceSessionMs, matchmaking: state.matchmaking }),
});

function serveMain(socket, context) {
  const { settings, state, log, port, id } = context;
  const write = (frame) => socket.write(lz4Literal(frame));
  const address = socket.remoteAddress;
  const tokens = settings.p2p?.bindLogins ? new LoginTokens(state.issuedTokens, address, session =>
    log("login-address-mismatch", { port, id, player: session.claims.nameOnPlatform })) : state.issuedTokens;
  const channels = new Map();
  socket.on("close", () => {
    for (const opened of channels.values()) {
      state.groupChannels.delete(opened);
      state.profileChannels.delete(opened);
      state.matchmaking?.leave(opened);
      state.chat?.close(opened);
    }
  });
  const assignments = new Map();
  let nextChannel = 1;
  let blocks = Buffer.alloc(0);
  let history = Buffer.alloc(0);
  let messages = Buffer.alloc(0);

  // A false routing-policy flag completes the handshake; then announce the services.
  write(packet(MESSAGE.routingPolicy, Buffer.from([0])));
  log("routing-policy-sent", { port, id, enabled: false });
  for (const name of SERVICES) {
    write(announcement(name));
    log("service-announced", { port, id, type: name });
  }

  const fail = (event, error) => {
    log(event, { port, id, message: error.message });
    socket.destroy();
  };

  const reply = (channel, result, extra = {}) => {
    if (!result) return;
    if (result.response)
      write(packet(MESSAGE.data, Buffer.concat([varint(channel), varint(result.response.length), result.response])));
    log(result.event, { port, id, channel, ...result.fields, ...extra });
  };

  const dispatch = (opened, opcode, body, control) => {
    if (control) {
      log("service-control-frame", { port, id, channel: opened.channel, type: opened.name, opcode, bytes: body.length });
      return;
    }
    if (opened.name === "group") {
      const returning = opened.groupSession?.menuReturnUntil > Date.now();
      const delayMs = opcode === 42 ? (returning ? settings.menuReturnDelayMs : settings.groupTokenDelayMs) : 0;
      scheduleGroupRequest(opcode, body, opened, tokens,
        () => ({ matchKey: settings.matchKey, gameServer: settings.gameServer, assignments,
          matches: state.matches, playerParty: state.matchmaking?.playerParty }), {
          delayMs,
          isActive: () => !socket.destroyed && channels.get(opened.channel) === opened,
          onResult: (result) => reply(opened.channel, result, { responseDelayMs: delayMs }),
          onError: (error) => fail("channel-error", error),
          askAgain: () => dispatch(opened, opcode, body, control),
        });
      return;
    }
    reply(opened.channel, HANDLERS[opened.name](opcode, body, opened, { ...context, address }));
  };

  const open = (payload) => {
    const r = new Reader(payload.subarray(1));
    const requestId = r.number(), name = r.string(63), service = r.string(63);
    r.done();
    const accepted = SERVICES.includes(name) && service === serviceName(name);
    if (channels.size >= MAX_CHANNELS) throw Error("Channel count limit");
    const channel = accepted ? nextChannel++ : 0;
    if (accepted) {
      const opened = { requestId, name, service, channel, tokens, pending: Buffer.alloc(0) };
      channels.set(channel, opened);
      if (name === "pvp_match" || name === "chat" || name === "profile_cache_front") opened.push = response => {
        if (name === "profile_cache_front" && socket.writableNeedDrain) return;
        write(packet(MESSAGE.data, Buffer.concat([varint(channel), varint(response.length), response])));
      };
      if (name === "group") {
        // Players are sent to another world through their open group channels.
        opened.push = (response) => {
          write(packet(MESSAGE.data, Buffer.concat([varint(channel), varint(response.length), response])));
          log("group-play-token-pushed", { port, id, channel, bytes: response.length });
        };
        state.groupChannels.add(opened);
      }
    }
    write(packet(MESSAGE.openResult, Buffer.concat([varint(requestId), varint(channel), Buffer.from([accepted ? 1 : 0])])));
    log("channel-open-replied", { port, id, requestId, name, service, channel, accepted });
  };

  const data = (payload) => {
    const r = new Reader(payload.subarray(1));
    const channel = r.number(), length = r.number(MAX_CHANNEL_DATA), bytes = r.bytes(length);
    r.done();
    const opened = channels.get(channel);
    if (!opened) throw Error("Unknown channel");
    const buffered = Buffer.concat([opened.pending, bytes]);
    if (buffered.length > MAX_CHANNEL_DATA) throw Error("Channel buffer limit");
    const { frames, rest } = splitFrames(buffered, MAX_CHANNEL_DATA);
    for (const frame of frames) {
      const nested = new Reader(frame.payload);
      const opcode = nested.number();
      log("channel-message", { port, id, channel, opcode, control: frame.control, length: frame.payload.length });
      dispatch(opened, opcode, nested.rest(), frame.control);
    }
    opened.pending = rest;
  };

  const close = (payload) => {
    const r = new Reader(payload.subarray(1));
    const channel = r.number();
    r.done();
    const opened = channels.get(channel);
    if (opened) {
      state.matchmaking?.leave(opened);
      state.chat?.close(opened);
    }
    state.groupChannels.delete(channels.get(channel));
    state.profileChannels.delete(channels.get(channel));
    channels.delete(channel);
    log("channel-closed", { port, id, channel, name: opened?.name });
  };

  const onMessage = (payload) => {
    log("proxy-message", { port, id, opcode: payload[0], length: payload.length });
    const handlers = {
      [MESSAGE.open]: [open, "open-error"],
      [MESSAGE.data]: [data, "channel-error"],
      [MESSAGE.close]: [close, "channel-close-error"],
    };
    if (handlers[payload[0]]) {
      const [handle, errorEvent] = handlers[payload[0]];
      try {
        handle(payload);
      } catch (error) {
        fail(errorEvent, error);
      }
    } else if (payload[0] === MESSAGE.keepAlive && payload.length === 1) {
      write(packet(MESSAGE.keepAliveReply));
      log("keepalive-replied", { port, id });
    }
  };

  const lz4Scratch = Buffer.allocUnsafe(65536);
  socket.on("data", (chunk) => {
    blocks = Buffer.concat([blocks, chunk]);
    const decoded = [];
    let decodedBytes = 0;
    let blockCount = 0;
    while (blocks.length >= 2) {
      const header = blocks.readUInt16LE(0), length = header & BLOCK_LENGTH_MASK;
      if (length === 0) {
        fail("block-error", Error("Empty compressed block"));
        return;
      }
      if (blocks.length < 2 + length) break;
      if (++blockCount > 128) {
        fail("block-error", Error("Too many compressed blocks in one chunk"));
        return;
      }
      if (header & ~BLOCK_LENGTH_MASK) {
        log("unsupported-block-flags", { port, id, flags: header >>> 13 });
        socket.destroy();
        return;
      }
      try {
        const block = lz4Decode(blocks.subarray(2, 2 + length), history, lz4Scratch);
        if (block.length === 0) {
          fail("block-error", Error("Empty decompressed block"));
          return;
        }
        decodedBytes += block.length;
        if (decodedBytes > 1_048_576) {
          fail("block-error", Error("Decompressed chunk exceeded limit"));
          return;
        }
        history = Buffer.concat([history, block]).subarray(-65536);
        decoded.push(block);
      } catch (error) {
        fail("block-error", error);
        return;
      }
      blocks = blocks.subarray(2 + length);
    }
    let split;
    try {
      split = splitFrames(Buffer.concat([messages, ...decoded]), MAX_MESSAGE);
    } catch (error) {
      fail("message-error", error);
      return;
    }
    messages = split.rest;
    for (const frame of split.frames) {
      if (socket.destroyed) return;
      if (frame.payload.length === 0) {
        fail("message-error", Error("Empty frame"));
        return;
      }
      onMessage(frame.payload);
    }
  });
}

/// Ping port: uncompressed. A ready message, then each ping request is echoed.
function servePing(socket, { log, port, id }) {
  socket.write(packet(PING.ready, varint(0)));
  log("proxy-ready-sent", { port, id });
  let pending = Buffer.alloc(0);
  socket.on("data", (chunk) => {
    let split;
    try {
      split = splitFrames(Buffer.concat([pending, chunk]), 64);
    } catch (error) {
      log("message-error", { port, id, message: error.message });
      socket.destroy();
      return;
    }
    pending = split.rest;
    for (const { payload } of split.frames) {
      log("proxy-message", { port, id, opcode: payload[0], length: payload.length });
      if (payload[0] === PING.request && payload.length <= 8) {
        socket.write(packet(PING.reply, payload.subarray(1)));
        log("ping-replied", { port, id });
      }
    }
  });
}

module.exports = { serveMain, servePing, SERVICES };
