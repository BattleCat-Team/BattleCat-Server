#!/bin/bash
# Moves this extension VPS to the version Main asked for. Run every minute by battlecat-update.timer.
set -euo pipefail
cd "$(dirname "$0")"
[ -s logs/wanted-version ] || exit 0
wanted=$(cat logs/wanted-version)
[[ $wanted =~ ^[A-Za-z0-9_][A-Za-z0-9_.-]{0,63}$ ]] || { echo "Main asked for an invalid version" >&2; exit 1; }
image=$(docker inspect -f '{{.Config.Image}}' battlecat-extension 2>/dev/null) || image=
[ "${image##*:}" != "$wanted" ] || exit 0

# Whatever fails here is tried again in a minute.
export BATTLECAT_VERSION=$wanted
docker compose pull -q
docker compose up -d
sed -i "s/^BATTLECAT_VERSION=.*/BATTLECAT_VERSION=$wanted/" .env
rm logs/wanted-version
echo "Updated from ${image##*:} to $wanted"
[ -z "$image" ] || docker image rm "$image" >/dev/null
