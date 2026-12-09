#!/usr/bin/env bash
set -euo pipefail

CERT_DIR="${XD_CERT_DIR:-/app/server/certs}"
HOST="${XD_PUBLIC_ADDRESS:-127.0.0.1}"
mkdir -p "$CERT_DIR" /app/server/logs /app/server/backend/data

if [[ ! -f "$CERT_DIR/probe-server.pem" || ! -f "$CERT_DIR/probe-server-key.pem" ]]; then
  echo "[battlecat] Generating self-signed backend TLS certificate for ${HOST}..."
  SAN="DNS:localhost,DNS:public-ubiservices.ubi.com,DNS:avatars.akamai-ubisoft.com,IP:127.0.0.1"
  if [[ "$HOST" =~ ^[0-9]+\.[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
    SAN="${SAN},IP:${HOST}"
  elif [[ "$HOST" != "localhost" ]]; then
    SAN="${SAN},DNS:${HOST}"
  fi
  openssl req -x509 -newkey rsa:2048 -nodes -days 3650 \
    -keyout "$CERT_DIR/probe-server-key.pem" \
    -out "$CERT_DIR/probe-server.pem" \
    -subj "/CN=${HOST}" \
    -addext "subjectAltName=${SAN}" \
    -addext "extendedKeyUsage=serverAuth" 2>/dev/null
fi

if [[ ! -f "$CERT_DIR/proxy-server.pem" || ! -f "$CERT_DIR/proxy-server-key.pem" ]]; then
  echo "[battlecat] Generating self-signed proxy TLS certificate for ${HOST}..."
  SAN="DNS:localhost,IP:127.0.0.1"
  if [[ "$HOST" =~ ^[0-9]+\.[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
    SAN="${SAN},IP:${HOST}"
  elif [[ "$HOST" != "localhost" ]]; then
    SAN="${SAN},DNS:${HOST}"
  fi
  openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes -days 3650 \
    -keyout "$CERT_DIR/proxy-server-key.pem" \
    -out "$CERT_DIR/proxy-server.pem" \
    -subj "/CN=${HOST}" \
    -addext "subjectAltName=${SAN}" \
    -addext "extendedKeyUsage=serverAuth" 2>/dev/null
fi

exec node /app/server/start_services.cjs /app/server
