#!/usr/bin/env bash
# Linux counterpart of start_services.bat: prepare dependencies, then run the supervisor.
set -euo pipefail
SERVER_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(dirname "$SERVER_DIR")"

command -v node >/dev/null || { echo "Node.js was not found. Install Node.js 24 or newer." >&2; exit 1; }

# First-time setup, in order: the game server binary, TLS certificates, Node
# dependencies and the data packs of the builds server.ini allows.
BINARY="$SERVER_DIR/bin/battlecat-gameserver"
if [[ ! -x "$BINARY" ]]; then
  BINARY="$ROOT/build/cargo/release/battlecat-gameserver"
fi
if [[ ! -x "$BINARY" ]]; then
  echo "Building the game server (first time)..."
  command -v cargo >/dev/null || { echo "Rust (cargo) was not found. Install Rust (stable) and run ./Start-Server.sh again." >&2; exit 1; }
  cargo build --release --manifest-path "$ROOT/server/gameserver/Cargo.toml"
  mkdir -p "$(dirname "$BINARY")"
  cp "$ROOT/server/gameserver/target/release/battlecat-gameserver" "$BINARY.tmp.$$"
  mv "$BINARY.tmp.$$" "$BINARY"
fi

python3 -c 'import cryptography' 2>/dev/null || {
  echo "Installing the certificate dependency (python3-cryptography)..."
  python3 -m pip install --user -r "$ROOT/tools/requirements.txt"
}
python3 "$ROOT/tools/provision-certificates.py" --cert-dir "$SERVER_DIR/certs"

node "$SERVER_DIR/prepare-services.cjs" "$SERVER_DIR"

# Install any missing data pack headlessly; the panel's Data packs page does the same.
ALLOWED="${XD_ALLOWED_BUILDS:-}"
if [[ -z "$ALLOWED" && -f "$SERVER_DIR/server.ini" ]]; then
  ALLOWED="$(sed -n 's/^[Aa]llowedBuilds[[:space:]]*=[[:space:]]*//p' "$SERVER_DIR/server.ini" | head -n 1 | tr -d '\r')"
fi
python3 "$ROOT/tools/install-data-packs.py" ${ALLOWED:+$ALLOWED} --data-dir "$ROOT/data"

exec node "$SERVER_DIR/start_services.cjs" "$SERVER_DIR"
