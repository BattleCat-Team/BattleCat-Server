# Internettests mit dem Windows-Server

Die Anleitung bezieht sich auf das Paket in `output/server` und die unten
angegebenen Ports. Servereinstellungen stehen in dessen `server.ini`; die Datei
`server/server.ini` im Quellprojekt ist nicht die laufende Konfiguration.
Änderungen im Panel speichern und die Serverdienste anschließend neu starten.

**1. Erreichbare IPv4 und feste Adresse im Heimnetz**

Dem Server-PC im Router eine feste DHCP-Zuordnung geben, beispielsweise
`192.168.178.50`. Diese lokale Adresse ist später das Ziel aller Portfreigaben.
Die öffentliche IPv4 steht im Internetstatus des Routers. Sie ist eine andere
Adresse und wird den Spielern bekanntgegeben.

Für direkte IPv4-Portfreigaben braucht der Anschluss eine öffentlich erreichbare
IPv4. Bei DS-Lite oder Carrier-Grade NAT reicht eine Freigabe im eigenen Router
nicht. Beim Anbieter eine öffentliche IPv4 anfragen oder für einen privaten
Test ein gemeinsames VPN-Netz verwenden. Bei zwei eigenen Routern hintereinander
muss die Weiterleitung auf beiden eingerichtet werden. Angaben zu privaten
WAN-Adressen und DS-Lite: [FRITZ!-Dokumentation](https://fritz.com/apps/knowledge-base/fritz-box-7520/1089_Adressbereich-der-IPv4-Adresse-der-Internetverbindung-bestimmen).

**2. Server konfigurieren**

Im Panel unter Settings → Network „Players from other computers: Allow“
aktivieren. Als „Public address“ die öffentliche IPv4 eintragen, ohne
`https://` und ohne Port. Eine kurze, auf diese IPv4 zeigende DNS-Adresse ist
ebenfalls möglich. Für den ersten Test genügt die IPv4. Die optionale
HTTPS-Adresse kann leer bleiben; der Server leitet sie aus PublicAddress und
BackendPort ab. PublicWebSocketURL kann ebenfalls leer bleiben.

Die HTTPS-Dienstnamen in den nativen Spielantworten bleiben absichtlich auf
`public-ubiservices.ubi.com`. Die DLL leitet sie innerhalb des Spielprozesses
an den im Launcher gewählten Server weiter. WebSocket, Proxy und Gameserver
kündigen dagegen die erreichbaren öffentlichen Adressen an.
Der Launcher übergibt die angekündigte Proxy-Listenadresse beim Spielstart
an die Routing-DLL. Deshalb müssen Spieler den aktuellen Launcher zusammen
mit `inject/BattleCat.dll` verwenden; ein Server-Update allein genügt nicht.

Die entsprechenden vorhandenen Einträge in `output/server/server.ini` sind:

```ini
[Server]
Name=BattleCat Test
Mode=open
AllowedBuilds=all
ListenAddress=0.0.0.0
PublicAddress=DEINE_OEFFENTLICHE_IPV4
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

Den Platzhalter ersetzen und die anderen vorhandenen Abschnitte beibehalten.
`0.0.0.0` ist die Bind-Adresse; als öffentliche Adresse darf sie nicht verwendet
werden. `Mode=open` erlaubt freie Profile per Name. `Mode=accounts` verlangt
Anmeldung mit Passwort; neue Konten benötigen dann RegistrationEnabled=true.

Für gemeinsame Practice-Tests `[Practice] PlayersPerWorld` größer als 1 setzen,
beispielsweise 12. Spieler desselben Builds teilen eine Practice-Welt, solange
dort Platz ist. Season 2 und Season 3 bleiben getrennt. Die Portfreigaben
implementieren keine zusätzlichen Match-Funktionen: Arena/TDM hat einen noch
live zu prüfenden Match-Ladepfad; vollständige Matchregeln fehlen. Practice
bleibt die bereits verfügbare gemeinsame Testwelt.

`[Practice] ZombieHorde` steuert die unveröffentlichte Zombie-Horde in der
Season-3-Practice: `Off`, `RabbidHunt` (die Buttons funktionieren erst, wenn ein
Spieler die neun Rabbids abgeschossen hat) oder `Ready` (sofort bereit).

**3. Routerfreigaben**

Jeden Eintrag auf die feste lokale IPv4 des Server-PCs weiterleiten. Externe und
interne Portnummer zunächst identisch setzen:

| Protokoll | Extern → intern | Dienst |
| --- | --- | --- |
| TCP | 443 → 443 | HTTPS-Backend und Launcher |
| TCP | 8443 → 8443 | Sicherer WebSocket |
| TCP | 11000 → 11000 | Key Store |
| TCP | 11001 → 11001 | Proxy-Liste |
| TCP | 11005 → 11005 | Proxy und Matchmaking |
| TCP | 11006 → 11006 | Proxy-Ping; trotz des Namens TCP |
| UDP | 20002 → 20002 | Season-2-Gameserver, QUIC |
| UDP | 20003 → 20003 | Season-3-Gameserver, QUIC |

Bei anderen Einstellungen die angepassten Ports verwenden. Der Proxy-Ping liegt
immer bei ProxyPort+1. Für nur einen zugelassenen Build genügt dessen UDP-Port.
Die Verwaltungsports 20097, 20098 und 20099 bleiben auf Loopback; dafür keine
Freigaben anlegen.

Die Standardports folgen der Season-Nummer. 20000 ist für Open Beta und 20001
für Season 1 vorgesehen; Listener entstehen erst, wenn diese Builds unterstützt
werden. Hoster können die Ports unterstützter Builds weiterhin in server.ini
überschreiben.

**4. Windows-Firewall**

Für dieselben Ports eingehende TCP- beziehungsweise UDP-Regeln einrichten.
Alternativ diese Befehle einmal in einer als Administrator gestarteten
PowerShell ausführen, sofern diese Ports verwendet werden:

```powershell
New-NetFirewallRule -DisplayName "BattleCat Test TCP" -Direction Inbound -Action Allow -Protocol TCP -LocalPort 443,8443,11000,11001,11005,11006 -Profile Any
New-NetFirewallRule -DisplayName "BattleCat Test UDP" -Direction Inbound -Action Allow -Protocol UDP -LocalPort 20002,20003 -Profile Any
```

Die Regeln öffnen ausschließlich die angegebenen Ports; die Firewall bleibt
aktiv. Referenz: [Microsoft New-NetFirewallRule](https://learn.microsoft.com/en-us/powershell/module/netsecurity/new-netfirewallrule).
Nach den Tests können diese beiden Regeln wieder entfernt werden:

```powershell
Remove-NetFirewallRule -DisplayName "BattleCat Test TCP"
Remove-NetFirewallRule -DisplayName "BattleCat Test UDP"
```

**5. Testclients verbinden**

Den Testern die Inhalte von `output/client` geben, damit sie diese in ihre
jeweilige unterstützte Spielinstallation kopieren. Die enthaltenen TLS-Dateien
müssen aus demselben Serverpaket stammen. Den Serverordner mit Kontodaten und
privaten Serverschlüsseln nicht als Clientpaket verteilen.

Im BattleCatLauncher einen Server mit `https://DEINE_OEFFENTLICHE_IPV4`
hinzufügen. Bei BackendPort ungleich 443 gehört der Port dazu, beispielsweise
`https://DEINE_OEFFENTLICHE_IPV4:9443`. Der Launcher kann die mitgelieferten
Testzertifikate über seine gespeicherte Serveridentität verwenden; dafür ist
keine Installation einer CA im Windows-Zertifikatsspeicher nötig. Bei einer
eigenen Domain muss DNS auf den Server zeigen; ein reiner HTTP-Reverse-Proxy
deckt die zusätzlichen TCP-Dienste und QUIC nicht ab.

Server im Panel starten, aus einem anderen Internetanschluss verbinden und
zuerst Hauptmenü, dann gemeinsame Practice prüfen. Tester brauchen im üblichen
Clientbetrieb keine eigenen Router-Portfreigaben. Für einen Test mit zwei
Spielern in derselben Welt denselben Build und unterschiedliche Profile nutzen.

**Wenn die Verbindung hängt**

- Launcher erreicht den Server nicht: HTTPS-Adresse, TCP 443 beziehungsweise
  BackendPort, Bind-Adresse, laufende Dienste und öffentliche IPv4 prüfen.
- Anmeldung klappt, Hauptmenü lädt endlos: WebSocket und alle vier Proxy-Ports
  sowie die angekündigten PublicAddress-/PublicBackendURL-Werte prüfen.
- Menü geht, Practice-Verbindung scheitert: den UDP-Port des betreffenden Builds
  und dessen öffentliche Gameserver-Adresse prüfen.
- Ein Porttest für TCP bestätigt keine UDP-Erreichbarkeit. Gameserver-Zugriff
  über einen echten Client testen.
- Ein Test aus demselben Heimnetz über die öffentliche Adresse kann an fehlendem
  NAT-Loopback scheitern. Deshalb den ersten Internettest durch jemanden außerhalb
  des Heimnetzes durchführen. Ein lokaler Launcher-Eintrag mit 127.0.0.1 ersetzt
  die vom Server angekündigten öffentlichen Proxy-/Gameserver-Adressen nicht.
- Ändert sich die öffentliche IPv4, PublicAddress aktualisieren und die Dienste
  neu starten; mit DNS auch dessen IPv4-Eintrag aktualisieren.

Diese Anleitung beschreibt die Einrichtung. Die Erreichbarkeit von einem
externen Anschluss muss separat getestet werden.
