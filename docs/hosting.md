# Hosting over the Internet

This guide opens a server built from `output/server` to players on other networks. Settings are in that folder's `server.ini` (not `server/server.ini` in the repository). Save changes in the panel, then restart the services.

## 1. Address

- Give the server PC a fixed address in your router (a DHCP reservation, for example `192.168.178.50`). All port forwards point to it.
- Your public IPv4 is shown in the router's Internet status. Players connect to that address.
- Port forwarding needs a public IPv4. Behind DS-Lite or carrier-grade NAT, forwarding in your own router is not enough: ask your provider for a public IPv4 or use a shared VPN for private tests. With two routers in a row, forward on both.

## 2. Server settings

In the panel under **Settings → Network**, tick **Allow** next to **Players from other computers** and enter your public IPv4 (or a DNS name pointing to it) as **Public address**, without `https://` or a port. `PublicBackendURL` and `PublicWebSocketURL` can stay empty; the server derives them.

The matching `server.ini` entries:

```ini
[Server]
Mode=open
AllowedBuilds=all
ListenAddress=0.0.0.0
PublicAddress=YOUR_PUBLIC_IPV4
PublicBackendURL=
PublicWebSocketURL=
BackendPort=443
WebSocketPort=8443
KeyStorePort=11000
ProxyListPort=11001
ProxyPort=11005
Season2Port=20002
Season3Port=20003
```

`0.0.0.0` is only the bind address; never use it as the public address. `Mode=accounts` requires a password; new accounts then need `RegistrationEnabled=true`. For a shared Practice Zone set `[Practice] PlayersPerWorld` above 1. Season 2 and Season 3 players never share a world.

## 3. Ports

Forward each port to the server PC, with the same external and internal number:

| Protocol | Port | Service |
|---|---|---|
| TCP | 443 | HTTPS backend and launcher |
| TCP | 8443 | Secure WebSocket |
| TCP | 11000 | Key store |
| TCP | 11001 | Proxy list |
| TCP | 11005 | Proxy and matchmaking |
| TCP | 11006 | Proxy ping (TCP despite the name; always `ProxyPort` + 1) |
| UDP | 20002 | Season 2 game server (QUIC) |
| UDP | 20003 | Season 3 game server (QUIC) |

Use your own numbers if you changed them. If you allow only one season, its UDP port is enough. Do not forward the console ports 20097-20099; they stay on loopback.

## 4. Windows Firewall

Allow the same ports inbound, for example from an administrator PowerShell:

```powershell
New-NetFirewallRule -DisplayName "BattleCat TCP" -Direction Inbound -Action Allow -Protocol TCP -LocalPort 443,8443,11000,11001,11005,11006 -Profile Any
New-NetFirewallRule -DisplayName "BattleCat UDP" -Direction Inbound -Action Allow -Protocol UDP -LocalPort 20002,20003 -Profile Any
```

Remove them again with `Remove-NetFirewallRule -DisplayName "BattleCat TCP"` (and `UDP`).

## 5. Players

Give players the contents of `output/client` from the same build; never hand out the server folder, which holds accounts and private keys. In the launcher they add `https://YOUR_PUBLIC_IPV4` (with `:port` if `BackendPort` is not 443). The launcher trusts the server's self-signed certificate on first contact; nobody needs to install a certificate. Players need no port forwarding.

A plain HTTP reverse proxy is not enough: the extra TCP services and QUIC must reach the server directly.

## Troubleshooting

| Symptom | Check |
|---|---|
| Launcher cannot reach the server | TCP 443 (or `BackendPort`), `ListenAddress`, services running, public IPv4 |
| Login works, menu loads forever | WebSocket and all four proxy ports, `PublicAddress` |
| Menu works, Practice or matches fail | The season's UDP port |

- A TCP port checker says nothing about UDP; test the game server with a real client.
- Testing your public address from inside your own network can fail without NAT loopback. Have someone outside test first.
- When your public IPv4 changes, update `PublicAddress` (or your DNS record) and restart the services.
