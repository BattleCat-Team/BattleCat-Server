const tls = require("node:tls");
const net = require("node:net");
const fs = require("node:fs");
const path = require("node:path");
const localAuth = require("./local-proxy-auth.cjs");
const { createGameAuthority } = require("../../backend/src/auth/game-authority.cjs");
const authority = createGameAuthority(path.resolve(__dirname, "../../backend", process.env.AUTH_DATA_DIRECTORY || "data"));
const localProfile = require("./local-proxy-profile.cjs");
const localGroup = require("./local-proxy-group.cjs");
const localMessaging = require("./local-proxy-messaging.cjs");
const localServerList = require("./local-proxy-server-list.cjs");
const localMatch = require("./local-proxy-match.cjs");
const matchKey = require("./match-tickets.cjs").ticketKey(process.env.XD_MATCHMAKING_KEY);
const localPartyGuid = process.env.XD_LOCAL_PARTY_ID
  ? localGroup.guid(process.env.XD_LOCAL_PARTY_ID)
  : undefined;
const connectionType = Number(
  process.env.XD_GAMESERVER_CONNECTION ||
    localGroup.DEFAULT_GAME_SERVER.connectionType,
);
const defaultGameServer = {
  address:
    process.env.XD_GAMESERVER_ADDRESS || localGroup.DEFAULT_GAME_SERVER.address,
  port: Number(
    process.env.XD_GAMESERVER_PORT || localGroup.DEFAULT_GAME_SERVER.port,
  ),
  connectionType,
};
localGroup.gameServerEndpoint(defaultGameServer);
const gameServer = localGroup.gameServerForSession(
  localGroup.parseGameServerEndpoints(
    process.env.XD_GAMESERVER_ENDPOINTS,
    connectionType,
  ),
  defaultGameServer,
);
const groupTokenResponseDelayMs = Number.parseInt(
  process.env.XD_GROUP_TOKEN_RESPONSE_DELAY_MS || "0",
  10,
);
if (
  !Number.isSafeInteger(groupTokenResponseDelayMs) ||
  groupTokenResponseDelayMs < 0 ||
  groupTokenResponseDelayMs > 5000
)
  throw Error(
    "XD_GROUP_TOKEN_RESPONSE_DELAY_MS must be an integer from 0 to 5000",
  );
const root = path.resolve(__dirname, "../..");
const output = path.resolve(process.argv[2]);
fs.mkdirSync(output, { recursive: true });
const certRoot = path.join(root, "certs");
let sequence = 0;
const sockets = new Set();
// Auth and group use different TCP connections; session tokens must outlive the login socket.
const issuedTokens = new Map();
const matches = new Map();
const rawMode = process.argv.includes("--raw");
const sendProxyList = process.argv.includes("--proxy-list");
const tlsKick = process.argv.includes("--tls-kick");
const powMode = process.argv.includes("--pow-tls");
const proxyPort = Number(process.env.XD_PROXY_PORT || 11002);
const proxyId = Number(process.env.XD_PROXY_ID || 1);
const listenAddress = process.env.XD_LISTEN_ADDRESS || "127.0.0.1";
const publicAddress = process.env.XD_PUBLIC_ADDRESS || "127.0.0.1";
const keyStorePort = Number(process.env.XD_KEY_STORE_PORT || 11000);
const proxyListPort = Number(process.env.XD_PROXY_LIST_PORT || 11001);
const maxConnections = Number(process.env.XD_PROXY_MAX_CONNECTIONS || 256);
if (!Number.isSafeInteger(maxConnections) || maxConnections < 8 || maxConnections > 10000)
  throw Error("Invalid proxy connection limit");
const pingPort = proxyPort + 1;
const compressedMain = process.argv.includes("--compressed-main");
// Unknown discovery operations remain pending.
const probeServices = (process.env.XD_PROBE_SERVICES || "")
  .split(",")
  .filter(Boolean);
if (
  probeServices.some(
    (type) => !["messaging", "pvp_match", "group", "server_list"].includes(type),
  )
)
  throw Error("Unknown probe service");
const { lz4Literal, lz4Decode } = require("./proxy-lz4.cjs");
const secureContext = tls.createSecureContext({
  cert: fs.readFileSync(path.join(certRoot, "proxy-server.pem")),
  key: fs.readFileSync(path.join(certRoot, "proxy-server-key.pem")),
  minVersion: "TLSv1.2",
  ciphers: "ECDHE-ECDSA-AES256-GCM-SHA384",
  ecdhCurve: "prime256v1",
});
function varint(value) {
  const bytes = [];
  do {
    const next = value & 127;
    value = Math.floor(value / 128);
    bytes.push(next | (value ? 128 : 0));
  } while (value);
  return Buffer.from(bytes);
}
function packet(opcode, body) {
  const data = Buffer.concat([varint(opcode), body]);
  return Buffer.concat([varint(data.length * 2), data]);
}
function wireString(value) {
  const b = Buffer.from(value);
  return Buffer.concat([varint(b.length), b]);
}
function serviceAnnouncement(name, type) {
  // Bootstrap auth selects process_guid from the REST connection profile.
  const processGuid =
    type !== "auth"
      ? localAuth.PROFILE_PROCESS_GUID
      : process.env.XD_AUTH_PROCESS_GUID ||
        "c0d3c0d3-c0d3-c0d3-c0d3-c0d3c0d3c0d3";
  return packet(
    5,
    Buffer.concat([
      wireString(name),
      varint(2),
      wireString("type"),
      wireString(type),
      wireString("process_guid"),
      wireString(processGuid),
    ]),
  );
}
function readChannelOpen(message) {
  let offset = 1;
  function number() {
    let value = 0;
    for (let n = 0; n < 5; n++) {
      if (offset >= message.length) throw Error("Truncated open");
      const b = message[offset++];
      value += (b & 127) * 2 ** (7 * n);
      if (!(b & 128)) {
        if (value > 0xffffffff) throw Error("Open integer overflow");
        return value;
      }
    }
    throw Error("Overlong open");
  }
  function string() {
    const n = number();
    if (n >= 64 || offset + n > message.length)
      throw Error("Open string bounds");
    const s = message.subarray(offset, offset + n).toString("utf8");
    offset += n;
    return s;
  }
  const requestId = number(),
    name = string(),
    service = string();
  if (offset !== message.length) throw Error("Trailing open data");
  return { requestId, name, service };
}
function proxyList() {
  // Proxy list: hash[32], string table, host index/port/proxy ID/kind/option entries.
  const host = Buffer.from(publicAddress);
  const entries = Buffer.concat([
    varint(2),
    ...[0, 1].flatMap((kind) => [
      varint(0),
      varint(compressedMain && kind === 1 ? pingPort : proxyPort),
      varint(proxyId),
      varint(kind),
      varint(0),
    ]),
  ]);
  const body = Buffer.concat([
    require("node:crypto").createHash("sha256").update(entries).digest(),
    varint(1),
    varint(host.length),
    host,
    entries,
  ]);
  const message = Buffer.concat([varint(0), body]);
  const version = Buffer.concat([varint(3), varint(0x418)]);
  return Buffer.concat([
    varint(version.length * 2 + 1),
    version,
    varint(message.length * 2),
    message,
  ]);
}
const log = (event, fields = {}) =>
  fs.appendFileSync(
    path.join(output, "proxy.ndjson"),
    JSON.stringify({ utc: new Date().toISOString(), event, ...fields }) + "\n",
  );
const servers = [
  keyStorePort,
  proxyListPort,
  ...(sendProxyList ? [proxyPort, ...(compressedMain ? [pingPort] : [])] : []),
].map((port) => {
  const accept = (socket) => {
    const id = ++sequence;
    const file = path.join(output, `${port}-${id}.bin`);
    let bytes = 0;
    log("connected", {
      port,
      id,
      protocol: socket.getProtocol?.(),
      authorized: socket.authorized,
      authorizationError: socket.authorizationError,
    });
    if (
      compressedMain &&
      port === proxyPort &&
      process.env.XD_ANNOUNCE_AUTH === "1"
    ) {
      // A false routing-policy flag completes the handshake; auth remains separate.
      socket.write(lz4Literal(packet(7, Buffer.from([0]))));
      log("routing-policy-sent", { port, id, enabled: false });
      socket.write(
        lz4Literal(serviceAnnouncement("revival-local-auth", "auth")),
      );
      log("auth-service-announced", { port, id });
      if (process.env.XD_ANNOUNCE_PROFILE === "1") {
        socket.write(
          lz4Literal(
            serviceAnnouncement("revival-local-profile", "profile_client"),
          ),
        );
        log("profile-service-announced", { port, id });
      }
      for (const type of probeServices) {
        socket.write(
          lz4Literal(serviceAnnouncement(`revival-local-${type}`, type)),
        );
        log("probe-service-announced", { port, id, type });
      }
    }
    if (sendProxyList && port === proxyListPort) {
      const packet = proxyList();
      socket.write(packet);
      log("list-sent", {
        port,
        id,
        bytes: packet.length,
        header: packet.subarray(0, 4).toString("hex"),
      });
    }
    if (powMode && port === (compressedMain ? pingPort : proxyPort)) {
      socket.write(packet(0, varint(0)));
      log("proxy-ready-sent", { port, id });
    }
    let pendingApp = Buffer.alloc(0);
    let pendingBlocks = Buffer.alloc(0);
    let receiveHistory = Buffer.alloc(0);
    let nextChannel = 1;
    const channels = new Map();
    const playTokenAssignments = new Map();
    socket.on("data", (data) => {
      bytes += data.length;
      if (bytes > 1024 * 1024) {
        socket.destroy();
        return;
      }
      fs.appendFileSync(file, data);
      log("data", { port, id, length: data.length, total: bytes });
      if (powMode && (port === proxyPort || port === pingPort)) {
        if (compressedMain && port === proxyPort) {
          pendingBlocks = Buffer.concat([pendingBlocks, data]);
          let decoded = [];
          while (pendingBlocks.length >= 2) {
            const h = pendingBlocks.readUInt16LE(0),
              len = h & 0x1fff;
            if (pendingBlocks.length < 2 + len) break;
            if (h & 0xe000) {
              log("unsupported-block-flags", { port, id, flags: h >>> 13 });
              socket.destroy();
              return;
            }
            try {
              const block = lz4Decode(
                pendingBlocks.subarray(2, 2 + len),
                receiveHistory,
              );
              decoded.push(block);
              receiveHistory = Buffer.concat([receiveHistory, block]).subarray(
                -65536,
              );
            } catch (error) {
              log("block-error", { port, id, message: error.message });
              socket.destroy();
              return;
            }
            pendingBlocks = pendingBlocks.subarray(2 + len);
          }
          data = Buffer.concat(decoded);
        }
        pendingApp = Buffer.concat([pendingApp, data]);
        while (pendingApp.length) {
          let size = 0,
            shift = 0,
            header = 0;
          for (const byte of pendingApp) {
            size += (byte & 127) * 2 ** shift;
            header++;
            if (!(byte & 128)) break;
            shift += 7;
            if (shift > 28) {
              socket.destroy();
              return;
            }
          }
          if (
            pendingApp[header - 1] & 128 ||
            pendingApp.length < header + (size >>> 1)
          )
            break;
          const message = pendingApp.subarray(header, header + (size >>> 1));
          pendingApp = pendingApp.subarray(header + (size >>> 1));
          log("proxy-message", {
            port,
            id,
            opcode: message[0],
            length: message.length,
          });
          if (compressedMain && port === proxyPort && message[0] === 0) {
            try {
              const opened = readChannelOpen(message);
              const accepted =
                (opened.service === "revival-local-auth" &&
                  opened.name === "auth") ||
                (process.env.XD_ANNOUNCE_PROFILE === "1" &&
                  opened.service === "revival-local-profile" &&
                  opened.name === "profile_client") ||
                (probeServices.includes(opened.name) &&
                  opened.service === `revival-local-${opened.name}`);
              if (channels.size >= 32) throw Error("Channel count limit");
              const channel = accepted ? nextChannel++ : 0;
              if (accepted) {
                opened.channel = channel;
                channels.set(channel, opened);
              }
              socket.write(
                lz4Literal(
                  packet(
                    1,
                    Buffer.concat([
                      varint(opened.requestId),
                      varint(channel),
                      Buffer.from([accepted ? 1 : 0]),
                    ]),
                  ),
                ),
              );
              log("channel-open-replied", {
                port,
                id,
                ...opened,
                channel,
                accepted,
              });
            } catch (error) {
              log("open-error", { port, id, message: error.message });
              socket.destroy();
              return;
            }
          }
          if (compressedMain && port === proxyPort && message[0] === 3) {
            try {
              const reader = new localAuth.Reader(message.subarray(1));
              const channel = reader.number(),
                length = reader.number(65536),
                payload = reader.bytes(length);
              reader.done();
              const opened = channels.get(channel);
              if (!opened) throw Error("Unknown channel");
              const buffered = Buffer.concat([
                opened.pending || Buffer.alloc(0),
                payload,
              ]);
              if (buffered.length > 65536) throw Error("Channel buffer limit");
              let offset = 0;
              while (offset < buffered.length) {
                const frameReader = new localAuth.Reader(
                  buffered.subarray(offset),
                );
                let frameHeader;
                try {
                  frameHeader = frameReader.number(131072);
                } catch (error) {
                  if (error.message === "Truncated integer") break;
                  throw error;
                }
                const frameLength = Math.floor(frameHeader / 2);
                if (buffered.length - offset - frameReader.offset < frameLength)
                  break;
                const frame = frameReader.bytes(frameLength);
                offset += frameReader.offset;
                const nested = new localAuth.Reader(frame),
                  opcode = nested.number();
                log("channel-message", {
                  port,
                  id,
                  channel,
                  opcode,
                  control: Boolean(frameHeader & 1),
                  length: frame.length,
                });
                if (
                  opened.name === "auth" &&
                  opcode === 0 &&
                  !(frameHeader & 1) &&
                  process.env.XD_LOCAL_AUTH === "1"
                ) {
                  if (process.env.AUTH_MODE === "accounts")
                    throw Error("Protected game access requires the upcoming client integration");
                  const login = localAuth.parseLogin(
                    nested.bytes(frame.length - nested.offset),
                    authority.verify,
                  );
                  const response = localAuth.authResponse(login, issuedTokens, maxConnections * 4, authority.verify);
                  socket.write(
                    lz4Literal(
                      packet(
                        3,
                        Buffer.concat([
                          varint(channel),
                          varint(response.length),
                          response,
                        ]),
                      ),
                    ),
                  );
                  log("local-auth-replied", {
                    port,
                    id,
                    channel,
                    authenticationMode: process.env.AUTH_MODE || "open",
                    bytes: response.length,
                  });
                }
                if (
                  opened.name === "profile_client" &&
                  !(frameHeader & 1) &&
                  process.env.XD_LOCAL_PROFILE === "1"
                ) {
                  const result = localProfile.handleProfile(
                    opcode,
                    nested.bytes(frame.length - nested.offset),
                    opened,
                    issuedTokens,
                  );
                  if (result.response)
                    socket.write(
                      lz4Literal(
                        packet(
                          3,
                          Buffer.concat([
                            varint(channel),
                            varint(result.response.length),
                            result.response,
                          ]),
                        ),
                      ),
                    );
                  log(result.event, { port, id, channel, ...result.fields });
                }
                if (
                  opened.name === "group" &&
                  !(frameHeader & 1) &&
                  process.env.XD_LOCAL_GROUP === "1"
                ) {
                  const body = nested.bytes(frame.length - nested.offset);
                  const delay = opcode === 42 ? groupTokenResponseDelayMs : 0;
                  localGroup.scheduleGroupRequest(
                    opcode,
                    body,
                    opened,
                    issuedTokens,
                    () => ({
                      serverPlayToken:
                        process.env.XD_LOCAL_GROUP_SERVER_TOKEN === "1",
                      partyGuid: localPartyGuid,
                      gameServer,
                      assignments: playTokenAssignments,
                      matches,
                      latestChannel: nextChannel - 1,
                    }),
                    {
                      delayMs: delay,
                      isActive: () =>
                        !socket.destroyed && channels.get(channel) === opened,
                      onResult: (result) => {
                        if (result.response)
                          socket.write(
                            lz4Literal(
                              packet(
                                3,
                                Buffer.concat([
                                  varint(channel),
                                  varint(result.response.length),
                                  result.response,
                                ]),
                              ),
                            ),
                          );
                        log(result.event, {
                          port,
                          id,
                          channel,
                          ...result.fields,
                          responseDelayMs: delay,
                        });
                      },
                      onError: (error) => {
                        log("channel-error", {
                          port,
                          id,
                          message: error.message,
                        });
                        socket.destroy();
                      },
                    },
                  );
                } else if (
                  opened.name === "messaging" &&
                  !(frameHeader & 1) &&
                  process.env.XD_LOCAL_MESSAGING === "1"
                ) {
                  const result = localMessaging.handleMessaging(
                    opcode,
                    nested.bytes(frame.length - nested.offset),
                    opened,
                    issuedTokens,
                  );
                  if (result.response)
                    socket.write(
                      lz4Literal(
                        packet(
                          3,
                          Buffer.concat([
                            varint(channel),
                            varint(result.response.length),
                            result.response,
                          ]),
                        ),
                      ),
                    );
                  log(result.event, { port, id, channel, ...result.fields });
                } else if (
                  opened.name === "server_list" &&
                  !(frameHeader & 1) &&
                  process.env.XD_LOCAL_SERVER_LIST === "1"
                ) {
                  const result = localServerList.handleServerList(
                    opcode,
                    nested.bytes(frame.length - nested.offset),
                    opened,
                    issuedTokens,
                    { gameServer, matches },
                  );
                  if (result.response)
                    socket.write(
                      lz4Literal(
                        packet(
                          3,
                          Buffer.concat([
                            varint(channel),
                            varint(result.response.length),
                            result.response,
                          ]),
                        ),
                      ),
                    );
                  log(result.event, { port, id, channel, ...result.fields });
                } else if (opened.name === "pvp_match" && !(frameHeader & 1)) {
                  const result = localMatch.handleMatch(
                    opcode, nested.bytes(frame.length - nested.offset), opened, issuedTokens,
                    { key: matchKey, gameServer, matches },
                  );
                  if (result.response)
                    socket.write(lz4Literal(packet(3, Buffer.concat([
                      varint(channel), varint(result.response.length), result.response,
                    ]))));
                  log(result.event, { port, id, channel, ...result.fields });
                } else if (probeServices.includes(opened.name)) {
                  log("probe-service-operation-pending", {
                    port,
                    id,
                    channel,
                    type: opened.name,
                    opcode,
                    bytes: frame.length - nested.offset,
                  });
                }
              }
              opened.pending = buffered.subarray(offset);
            } catch (error) {
              log("channel-error", { port, id, message: error.message });
              socket.destroy();
              return;
            }
          }
          if (compressedMain && port === proxyPort && message[0] === 2) {
            try {
              const reader = new localAuth.Reader(message.subarray(1));
              channels.delete(reader.number());
              reader.done();
            } catch (error) {
              log("channel-close-error", { port, id, message: error.message });
              socket.destroy();
              return;
            }
          }
          if (
            port === (compressedMain ? pingPort : proxyPort) &&
            message[0] === 1 &&
            message.length <= 8
          ) {
            socket.write(packet(2, message.subarray(1)));
            log("ping-replied", { port, id });
          }
          if (
            compressedMain &&
            port === proxyPort &&
            message[0] === 9 &&
            message.length === 1
          ) {
            socket.write(lz4Literal(packet(10, Buffer.alloc(0))));
            log("keepalive-replied", { port, id });
          }
        }
      }
    });
    socket.on("close", () => log("closed", { port, id, bytes }));
  };
  const server = powMode
    ? net.createServer((socket) => {
        const challenge = require("node:crypto").randomBytes(32);
        const body = Buffer.concat([
          varint(1),
          varint(1),
          varint(challenge.length),
          challenge,
        ]);
        socket.write(Buffer.concat([varint(body.length * 2), body]));
        log("pow-challenge", { port, difficulty: 1 });
        let pending = Buffer.alloc(0);
        function readPow(data) {
          pending = Buffer.concat([pending, data]);
          if (pending.length > 4096) {
            socket.destroy();
            return;
          }
          let value = 0,
            shift = 0,
            header = 0;
          for (const byte of pending) {
            value += (byte & 127) * 2 ** shift;
            header++;
            if (!(byte & 128)) break;
            shift += 7;
            if (shift > 28) {
              socket.destroy();
              return;
            }
          }
          if (
            header === 0 ||
            pending[header - 1] & 128 ||
            pending.length < header + (value >>> 1)
          )
            return;
          const frame = pending.subarray(header, header + (value >>> 1));
          log("pow-response", {
            port,
            bytes: frame.length,
            hex: frame.toString("hex"),
          });
          if (
            frame.length !== 7 ||
            frame[0] !== 1 ||
            frame[1] !== 0 ||
            frame[2] !== 4
          ) {
            socket.destroy();
            return;
          }
          const digest = require("node:crypto")
            .createHash("sha256")
            .update(challenge)
            .update(frame.subarray(3))
            .digest();
          const valid = digest.readUInt32BE(0) <= 0x80000000;
          log("pow-verified", { port, valid });
          if (!valid) {
            socket.destroy();
            return;
          }
          socket.removeListener("data", readPow);
          socket.write(Buffer.from([4, 0, 1]));
          const remainder = pending.subarray(header + (value >>> 1));
          if (remainder.length) socket.unshift(remainder);
          const secured = new tls.TLSSocket(socket, {
            isServer: true,
            secureContext,
            enableTrace: process.env.XD_TLS_TRACE === "1",
          });
          secured.on("secure", () => accept(secured));
          secured.on("error", (error) =>
            log("tls-error", {
              port,
              code: error.code,
              message: error.message,
            }),
          );
        }
        socket.on("data", readPow);
      })
    : rawMode
      ? net.createServer(accept)
      : tls.createServer(
          {
            cert: fs.readFileSync(path.join(certRoot, "probe-server.pem")),
            key: fs.readFileSync(path.join(certRoot, "probe-server-key.pem")),
            ca: fs.readFileSync(path.join(certRoot, "probe-ca.pem")),
            requestCert: true,
            rejectUnauthorized: false,
          },
          accept,
        );
  server.on("connection", (socket) => {
    if (sockets.size >= maxConnections) {
      socket.destroy();
      return;
    }
    sockets.add(socket);
    if (tlsKick) {
      socket.write(Buffer.from("160303000400000000", "hex"));
      log("tls-hello-request", { port });
    }
    socket.setTimeout(30000, () => socket.destroy());
    socket.on("close", () => sockets.delete(socket));
    socket.on("error", (error) =>
      log("socket-error", { port, code: error.code }),
    );
  });
  server.on("tlsClientError", (error) =>
    log("tls-error", { port, code: error.code, message: error.message }),
  );
  server.on("error", (error) => {
    log("server-error", { port, message: error.message });
    process.exitCode = 1;
  });
  server.listen(port, listenAddress, () => log("listening", { port }));
  return server;
});
function close() {
  for (const socket of sockets) socket.destroy();
  for (const server of servers) server.close();
  authority.close();
}
process.on("SIGINT", close);
process.on("SIGTERM", close);
const durationMinutes = Number(process.env.XD_PROXY_DURATION_MINUTES || 15);
if (
  !Number.isFinite(durationMinutes) ||
  durationMinutes < 1 ||
  durationMinutes > 240
)
  throw Error("Invalid diagnostic duration");
if (!process.argv.includes("--persistent"))
  setTimeout(close, durationMinutes * 60 * 1000).unref();
