# syntax=docker/dockerfile:1

FROM rust:1-bookworm AS gameserver-builder
WORKDIR /src
COPY server/gameserver ./server/gameserver
RUN cargo build --release --manifest-path server/gameserver/Cargo.toml

FROM node:24-bookworm-slim AS runtime
RUN apt-get update && apt-get install -y --no-install-recommends \
      ca-certificates openssl python3 curl \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /app
COPY server/backend/package.json ./server/backend/package.json
RUN cd /app/server/backend && npm install --omit=dev --no-audit --no-fund

COPY server/backend ./server/backend
COPY server/proxy ./server/proxy
COPY server/config.cjs server/data-packs.cjs server/prepare-services.cjs server/start_services.cjs server/server.ini ./server/
COPY tools/provision-certificates.py tools/client_certificates.py ./tools/
COPY --from=gameserver-builder /src/server/gameserver/target/release/battlecat-gameserver /app/server/bin/battlecat-gameserver
COPY docker-entrypoint.sh /usr/local/bin/docker-entrypoint.sh
RUN sed -i 's/\r$//' /usr/local/bin/docker-entrypoint.sh \
    && chmod +x /usr/local/bin/docker-entrypoint.sh /app/server/bin/battlecat-gameserver \
    && mkdir -p /app/server/certs /app/server/logs /app/server/backend/data

ENV XD_LISTEN_ADDRESS=0.0.0.0 \
    XD_DATA_DIR=/app/data \
    NODE_ENV=production

EXPOSE 443/tcp 8443/tcp 11000/tcp 11001/tcp 11005/tcp 11006/udp 11009/tcp 20002/udp 20003/udp

HEALTHCHECK --interval=30s --timeout=5s --start-period=20s --retries=3 \
  CMD curl -sk https://127.0.0.1:${PORT:-443}/healthz | grep -q '"status":"ok"' || exit 1

ENTRYPOINT ["/usr/local/bin/docker-entrypoint.sh"]
