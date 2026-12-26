#!/bin/sh
# Installs or updates the backup timer on the Docker host. Run as root; the server keeps running.
set -eu
cd "$(dirname "$0")"
install -D -m 0755 battlecat-backup.py /usr/local/lib/battlecat/battlecat-backup.py
install -m 0644 battlecat-backup.service battlecat-backup.timer /etc/systemd/system/
systemctl daemon-reload
systemctl enable --now battlecat-backup.timer
systemctl start battlecat-backup.service
journalctl -u battlecat-backup.service -n 3 --no-pager -o cat
