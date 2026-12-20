export const NATIVE_BACKEND_ORIGIN = "https://public-ubiservices.ubi.com";

export function publicEndpoints(config) {
  const origin = config.publicBackendUrl || NATIVE_BACKEND_ORIGIN;
  const publicUrl = new URL(origin);
  if (publicUrl.protocol !== "https:" || publicUrl.username || publicUrl.password ||
      publicUrl.pathname !== "/" || publicUrl.search || publicUrl.hash)
    throw new Error("PUBLIC_BACKEND_URL must be an HTTPS origin without a path or credentials");
  const hostname = config.publicBackendUrl ? publicUrl.hostname : "127.0.0.1";
  const websocketOrigin = config.publicWebSocketUrl || `wss://${hostname}:${config.wsPort ?? 8443}`;
  const websocket = new URL(websocketOrigin);
  if (websocket.protocol !== "wss:" || websocket.username || websocket.password ||
      websocket.pathname !== "/" || websocket.search || websocket.hash)
    throw new Error("PUBLIC_WEBSOCKET_URL must be a WSS origin without a path or credentials");
  const address = config.publicAddress ?? "127.0.0.1";
  if (!/^[A-Za-z0-9][A-Za-z0-9.-]{0,252}$/u.test(address) || address === "0.0.0.0")
    throw new Error("Public address must be an IPv4 address or hostname players can reach");
  return Object.freeze({ origin: publicUrl.origin, websocketOrigin: websocket.origin,
    websocketUrl: `${websocket.origin}/v1/websocket`, proxyList: `${address}:${config.proxyListPort ?? 11001}`,
    keyStore: `${address}:${config.keyStorePort ?? 11000}`, peer: `${address}:${config.peerPort ?? 11007}`, override: Boolean(config.publicBackendUrl) });
}

export function advertisedResponse(result, endpoints) {
  if (!result || !endpoints) return result;
  function replace(value, key) {
    if (typeof value === "string" && !["name", "username", "nameOnPlatform", "ticket", "sessionKey"].includes(key)) {
      let text = value.replaceAll("wss://127.0.0.1:8443", endpoints.websocketOrigin)
        .replaceAll("127.0.0.1:11001", endpoints.proxyList).replaceAll("127.0.0.1:11000", endpoints.keyStore);
      if (endpoints.override) {
        // The native SDK stops issuing follow-up requests with IP-based HTTPS URLs.
        // BattleCatCore routes this service name to the backend selected in the launcher.
        for (const original of ["https://{env}public-ubiservices.ubi.com", "https://msr-{env}public-ubiservices.ubi.com",
          "https://public-ubiservices.ubi.com", "https://127.0.0.1", "https://public-ubiservices.ubisoft.cn", "https://gaap.ubiservices.ubi.com:12000"])
          text = text.replaceAll(original, NATIVE_BACKEND_ORIGIN);
        for (const original of ["wss://{env}public-ws-ubiservices.ubi.com", "wss://gaap.ubiservices.ubi.com:16000"])
          text = text.replaceAll(original, endpoints.websocketOrigin);
      }
      return text;
    }
    if (Array.isArray(value)) return value.map(item => replace(item, key));
    if (value && typeof value === "object" && !Buffer.isBuffer(value))
      return Object.fromEntries(Object.entries(value).map(([name, item]) => [name, replace(item, name)]));
    return value;
  }
  return { ...result, body: replace(result.body) };
}
