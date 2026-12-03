# ESP32-Board als Lautsprecher (Plan)

Stand: 2026-12-01. Server (`server/`) und Firmware (`firmware/`) sind gebaut, die Firmware ist aber noch nicht am Gerät getestet. Das Waveshare ESP32-S3-AUDIO-Board ist bestellt.

## Idee

Der Server zuhause (24/7-PC, Docker) führt **ida-server** aus (Ordner `server/`, eigenes Image, nur Rust).
Das Board ist nur Ohr und Mund: Wake-Word und Echo-Filter laufen auf dem Board, alles andere
(Gespräch mit IDA, Timer, Website) auf dem Server.

**Ein Programm für alle Räume.** Jedes Board ist ein eigener Raum. Ein neues Board meldet sich mit seiner
Kennung (MAC) und bekommt automatisch einen Raum. Alle Räume laufen gleichzeitig im selben Container, jedes
Gespräch ist getrennt (eigene Timer, eigene Lautstärke, eigene Anweisungen). **Kein Passwort und kein Token:**
Wer im Heimnetz ist, darf zugreifen. Den Port also nicht ins Internet stellen (auch nicht per Tunnel ohne Access).

## Aufbau

```
Board (ESP32-S3)                         Server (Docker, ein Container)
  Mikrofone ─► AEC + Wake-Word ─► WLAN ─►  ida-server
  Lautsprecher ◄─ Puffer ◄──────── WLAN ◄─   ├─ pro Raum: Gespräch mit IDA, Timer, Takt-Mischer
                                             └─ Website (Räume, Einstellungen, Test)
```

## Server (`server/`, gebaut)

- `docker compose up -d` im Ordner `server/` (oder Image `ghcr.io/l8tenever/ida-server`), Website auf Port 8080.
- Aus dem Pi-Programm übernommen: Ticket und WebSocket zu IDA, Stille- und Zeitende, Timer/Wecker.
- Weggelassen: Vosk (nur ein Wake-Word, das Board erkennt es), zweiter Name, Echo-Filter, Kalibrierung,
  WLAN, Bluetooth, WARP, Anwesenheit, Offline-Ansagen, Login.
- Pro Raum ein **Takt-Mischer**: IDA schickt Stimme schneller als in Echtzeit, der Server gibt sie in 20-ms-Blöcken
  an das Board weiter. Dadurch bleibt der Puffer des Boards klein und „Stopp“ wirkt sofort.
- Bricht das Board ab, endet das Gespräch. Meldet sich dasselbe Board neu, ersetzt die neue Verbindung die alte.
- Getestet: Ende-zu-Ende-Tests mit simuliertem Board und gespieltem IDA (`cargo test` in `server/`).
- **Noch nicht drin: Spotify/Musik** (siehe unten). IDA bekommt kein Spotify-Gerät gemeldet und sagt dann auch keins an.

Gerätename bei IDA: jeder Raum meldet sich mit seinem eigenen Namen (Standard: Raumname in Kleinbuchstaben,
änderbar auf der Website) und dem gemeinsamen Schlüssel (pro Raum überschreibbar). Jeder Name muss in `VOICE_DEVICES`
von IDA stehen. Ob IDA mehrere Gespräche gleichzeitig pro Agent erlaubt („Stella ist gerade in zwei Gesprächen“),
ist noch zu prüfen.

### Protokoll `/board`

Vom Board (Text/JSON):
- `hello` { id, name?, version?, wake?, token? }: immer die erste Nachricht. `id` ist die MAC o. Ä.; `name` wird zum Raumnamen, wenn der Raum neu ist; `wake` ist das Wake-Word des Boards (nur zur Info); `token` muss stimmen, wenn der Server mit `BOARD_TOKEN` läuft.
- `wake`: Wake-Word erkannt.
- `button` { action }: `mute`, `unmute`, `stop`, `volume_up`, `volume_down`.
- `stats` { format, rms[], peak[], out_rms, wakes, streaming }: alle 5 s die Pegel der Mikrofon-Kanäle (roh und gefiltert), nur zur Fehlersuche. Der Server zeigt die letzte Meldung in `/api/state` unter `stats`.

Vom Board (Binär): Mikrofon-PCM, 16 kHz, mono, 16 Bit, little endian, 20-ms-Blöcke.
Das Board streamt, solange der Zustand `connecting`, `listening` oder `talking` ist (auch wenn das Gespräch
von der Website gestartet wurde, nicht nur nach eigenem `wake`).

Zum Board (Text/JSON):
- `welcome` { room, volume, muted }
- `state` { idle | muted | connecting | listening | talking }: für die LEDs, nur bei Änderung.
- `speech` { on }: im Gespräch liegt der Pegel über der Schwelle `speech_rms` (zählt als Sprechen, hält das Gespräch offen). Das Board zeigt das am Ring weiß, sonst hellblau (Mikrofon offen, Ruhe). So sieht man, ob Geräusche im Raum schon als Sprechen gelten.
- `stop`: Wiedergabepuffer sofort leeren.
- `volume` { value }: 0–100.

Zum Board (Binär): Wiedergabe-PCM (Stimme, Signaltöne, Klingeln), 16 kHz, mono, 16 Bit, little endian,
im Echtzeit-Takt in 20-ms-Blöcken (640 Bytes). Das Board spielt mit etwa 150–250 ms Puffer.

## Spotify (noch offen)

Heute (Pi): Soloist → virtuelle Soundkarte → `parec` → Mischer → Lautsprecher. Für den Server gilt:
- Pro Raum eine eigene Soloist-Instanz (eigener Name in der Spotify-App, eigenes Konto, eigener Zustandsordner und Port,
  eigene virtuelle Soundkarte). So kann jeder Raum etwas anderes spielen.
- Der Mischer bekommt eine Musik-Warteschlange pro Raum; beim Wake-Word wird die Musik leiser.
- Soloist braucht Host-Netzwerk, damit die Spotify-App es findet. Ob mehrere Instanzen auf einem Host sauber
  nebeneinander laufen (mDNS, Ports, Schlüssel), ist **nicht getestet**.
- IDA-Musikbefehle gehen heute an Simons Konto; für Räume mit anderem Konto muss festgelegt werden, wie IDA den Raum anspricht.
- Gleiche Musik in mehreren Räumen (Gruppe) braucht Zeitstempel und eine gemeinsame Uhr: eigener, späterer Schritt.

## Firmware auf dem Board (`firmware/`, gebaut, ungetestet)

ESP-IDF 5.5 in C, Details und Aufspielen in `firmware/README.md`.
1. Start: beim ersten Mal Setup-Hotspot `IDA-Board-XXXX` (WLAN, Server, Raum), danach WLAN und `ws://<server>:8080/board`,
   `hello` mit MAC, bei Abbruch neu verbinden.
2. Zuhören: ES7210 (2 Mikrofone + Lautsprecher-Referenz), esp-sr AFE mit Echo-Filter, Wake-Word „Computer“ (WakeNet).
3. Bei Wake-Word oder einer Taste (ohne laufendes Gespräch startet jede Taste eins): `wake` senden und sofort das gefilterte Mikrofon streamen, bis `idle` oder `muted` kommt.
4. Abspielen: Ringpuffer (150 ms Vorlauf) → ES8311 → Verstärker (EXIO 8). Bei `stop` Puffer leeren.
5. LED-Ring zeigt den Zustand, Tasten: ohne Gespräch startet jede (auch BOOT) eins; im Gespräch lauter, leiser, Mitte/BOOT beenden (Mitte lang stumm, 8 s Setup).
6. Partitionen sind OTA-fähig; das Update übers Netz selbst fehlt noch.

### Wake-Word
Fertiges Wort von Espressif („Computer“, in menuconfig austauschbar). Die Erkennung steckt hinter `firmware/main/wake.h`,
ein eigenes Wort (z. B. microWakeWord) kommt später als weitere Umsetzung dazu. Der Server erkennt selbst kein Wake-Word;
ohne Wort geht ein Gespräch per Taste oder über die Website.

## Reihenfolge

1. ~~Server-Image und `/board`-Protokoll mit Tests~~ (fertig, `server/`)
2. ~~Firmware~~ (gebaut, `firmware/`); am Board testen, sobald es da ist
3. Spotify zum Board, mehrere Räume testen
4. Eigenes Wake-Word
5. Später: Gruppe

## Offene Punkte

- Laufen mehrere Soloist-Instanzen auf einem Host (mDNS, Ports, Schlüssel)? Braucht jede einen eigenen Schlüssel?
- Erlaubt IDA mehrere gleichzeitige Gespräche mit demselben Agenten (Stella)? Das Ticket meldet `busy`, wenn schon zwei laufen.
- Hat das Board einen brauchbaren Referenzkanal für die Echo-Filterung (laut Datenblatt vorgesehen, am Gerät prüfen)?
- Hat das Board eine Klinkenbuchse oder nur den Lautsprecher-Anschluss?
- Wie spricht IDA bei Musikbefehlen den richtigen Raum an?
