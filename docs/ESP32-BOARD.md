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
                                             └─ /api für IDA (Einstellungen → Lautsprecher)
```

## Server (`server/`, gebaut)

- `docker compose up -d` im Ordner `server/` (oder Image `ghcr.io/l8tenever/ida-server`), Port 8080; eingestellt wird in IDA unter Einstellungen → Lautsprecher (`SPEAKER_URL`).
- Aus dem Pi-Programm übernommen: Ticket und WebSocket zu IDA, Stille- und Zeitende, Timer/Wecker.
- Weggelassen: Vosk (nur ein Wake-Word, das Board erkennt es), zweiter Name, Echo-Filter, Kalibrierung,
  WLAN, Bluetooth, WARP, Anwesenheit, Offline-Ansagen, Login.
- Pro Raum ein **Takt-Mischer**: IDA schickt Stimme schneller als in Echtzeit, der Server gibt sie in 20-ms-Blöcken
  an das Board weiter. Dadurch bleibt der Puffer des Boards klein und „Stopp“ wirkt sofort.
- Bricht das Board ab, endet das Gespräch. Meldet sich dasselbe Board neu, ersetzt die neue Verbindung die alte.
- Getestet: Ende-zu-Ende-Tests mit simuliertem Board und gespieltem IDA (`cargo test` in `server/`).
- **Spotify** (siehe unten): jeder Raum ist ein eigenes Spotify-Connect-Gerät im Server, die Musik wird unter die Stimme gemischt.

Gerätename bei IDA: jeder Raum meldet sich mit seinem eigenen Namen (Standard: Raumname in Kleinbuchstaben,
änderbar auf der Website) und dem gemeinsamen Schlüssel (pro Raum überschreibbar). Jeder Name muss in `VOICE_DEVICES`
von IDA stehen. Ob IDA mehrere Gespräche gleichzeitig pro Agent erlaubt („Stella ist gerade in zwei Gesprächen“),
ist noch zu prüfen.

### Ein Wort, ein Befehl

Der Server schickt beim Ticket `oneshot: true`. Nach dem Wake-Word sagt man direkt, was man will. IDA begrüßt nicht, führt
es aus, antwortet kurz und legt auf. Für die nächste Frage braucht es wieder das Wake-Word.

### Protokoll `/board`

Vom Board (Text/JSON):
- `hello` { id, name?, version?, wake?, token?, screen? }: immer die erste Nachricht. `screen` setzt die IDA Station (Pi mit Display), wenn der Ton über sie läuft. `id` ist die MAC o. Ä.; `name` wird zum Raumnamen, wenn der Raum neu ist; `wake` ist das Wake-Word des Boards (nur zur Info); `token` muss stimmen, wenn der Server mit `BOARD_TOKEN` läuft.
- `wake`: Wake-Word erkannt.
- `button` { action }: `mute`, `unmute`, `stop`, `stopword` („Stella stopp“ erkannt: wie `stop`, hält zusätzlich Spotify an), `volume_up`, `volume_down`.
- `media` { action }: nur von der Station (Spotify-Screen): `toggle`, `play`, `pause`, `next`, `prev`.
- `stats` { format, rms[], peak[], out_rms, wakes, streaming, rssi, uptime_s, reset }: alle 5 s die Pegel der Mikrofon-Kanäle (roh und gefiltert), WLAN-Stärke, Laufzeit und Reset-Grund (`esp_reset_reason`), nur zur Fehlersuche. Der Server zeigt die letzte Meldung in `/api/state` unter `stats`.

Vom Board (Binär): Mikrofon-PCM, 16 kHz, mono, 16 Bit, little endian, 20-ms-Blöcke.
Das Board streamt, solange der Zustand `connecting`, `listening` oder `talking` ist (auch wenn das Gespräch
von der Website gestartet wurde, nicht nur nach eigenem `wake`).

Zum Board (Text/JSON):
- `welcome` { room, volume, muted, wake_level, led_level }
- `state` { idle | muted | connecting | listening | talking | ringing }: für die LEDs, nur bei Änderung.
  `ringing` = Wecker/Timer klingelt: Wake-Word bleibt an (das Wort beendet das Klingeln), Mikrofon zu. Unbekannte Zustände behandelt das Board wie `idle`.
- `led` { level }: Helligkeit des LED-Rings in Prozent. Nachtmodus (Einstellungen `night_led`, `night_from`, `night_to` in vollen Stunden Europe/Berlin, `night_level`; Standard 22–7 Uhr, 10 %): der Server schickt den Wert beim Wechsel, das Board hat keine Uhr. Ältere Firmware ignoriert die Nachricht.
- `timer` { left, total }: nächster Timer des Raums (Wecker nicht) in Sekunden, nach `welcome` und bei jeder Änderung.
  Der Ring zählt damit selbst herunter (voll → leer). `left` 0 = kein Timer. Ältere Firmware ignoriert die Nachricht.
- `speech` { on }: ab dem Wake-Word spricht gerade jemand (hält das Gespräch offen). Als Sprechen zählt das Dreifache des Grundrauschens (aus `stats`), höchstens `speech_rms`. Das Board leuchtet dabei blau, sonst ist der Ring aus.
- `stop`: Wiedergabepuffer sofort leeren.
- `volume` { value }: 0–100.
- `wake` { level }: Empfindlichkeit des Wake-Words, 0 = Standard des Modells, 1–10 = empfindlicher (WakeNet-Schwelle 0,81 … 0,45). Wirkt sofort.

Nur zur Station (mit `screen` im hello; die Station gibt sie nicht ans Board weiter):
- `media` { running, playing, track, artist, cover, duration_ms, position_ms }: was Spotify im Raum spielt, nach `welcome` und bei jeder Änderung.
- `display` { until }: Display bis dahin anlassen (Unix-Sekunden, auch nachts), 0 = wieder normal. Kommt von IDA (`bildschirm_anzeigen`).

Zum Board (Binär): Wiedergabe-PCM (Stimme, Signaltöne, Klingeln), 16 kHz, mono, 16 Bit, little endian,
im Echtzeit-Takt in 20-ms-Blöcken (640 Bytes). Das Board spielt mit etwa 150–250 ms Puffer.

## IDA meldet sich von sich aus

IDA kann über den Lautsprecher etwas sagen, ohne dass jemand das Wake-Word sagt (Tool `lautsprecher_melden` in IDA, `POST /api/rooms/{id}/announce` { text }).
Das Board bekommt dazu nichts Neues: Der Server startet ein Gespräch wie bei der Taste, schickt im Ticket `announce` (und `oneshot: false`),
IDA sagt den Anlass in ein, zwei Sätzen und hört danach auf eine Antwort; kommt nichts, legt die Stille-Regel auf.

- **Standort pro Raum:** `lat`, `lon`, `radius_m` (Standard 150 m) in der Raum-Konfiguration (`PUT /api/rooms/{id}`), in IDA unter Einstellungen → Lautsprecher
  mit dem Knopf „Standort des Handys übernehmen“. Ohne Standort meldet sich IDA in diesem Raum nie von sich aus.
- **Nur wenn du da bist:** IDA fragt den Handy-Standort bei IDA Info (nicht älter als 15 Min, sonst weckt sie das Handy) und nimmt nur einen Raum, bei dem
  das Handy im Umkreis ist (plus die Ungenauigkeit, höchstens 50 m). Bei mehreren Lautsprechern gewinnt der, bei dem das Handy ist; stehen mehrere am selben Ort
  (GPS trennt keine Zimmer), der zuletzt benutzte. Ist das Handy nirgends in der Nähe, der Standort unbekannt oder der Raum belegt/stumm/getrennt, sagt sie nichts
  und das Tool meldet den Grund (dann kann IDA eine Nachricht schicken).
- Der Server lehnt die Meldung mit 409 ab, solange das Board nicht frei ist (Gespräch, Klingeln, Antwort, stumm, getrennt).

## Spotify

Jeder Raum ist ein Gerät in der Spotify-App (`server/src/spotify.rs`), ohne Änderung an der Firmware. Braucht Spotify Premium.

- **Abspielen:** Container `spotify` (Ordner `spotify/`, nur amd64) mit einem Chrome pro Raum und Spotifys offiziellem Web-Player.
  Der Ton geht als 16 kHz mono zum ida-server und wird dort unter die Stimme gemischt, im Gespräch und beim Klingeln leiser.
  librespot bekommt seit 2026 keine Audio-Schlüssel mehr, Soloist lässt sich nur aus demselben WLAN anmelden.
- **Anmeldung:** einmal in IDA (Einstellungen → Lautsprecher → Spotify). Der Server holt das Token über
  `POST /device/spotify` beim Voice-Dienst.
- **Port 8090** (`PLAYER_PORT`) gehört nur dem Player-Container: Er gibt das Spotify-Token heraus und darf nie veröffentlicht werden.
- IDA bekommt beim Ticket den Spotify-Namen des Raums, `music`-Befehle (play, pause, next, volume, load …) gehen an das Gerät.
- Mit einem Konto spielt immer nur ein Gerät zur selben Zeit (Spotify-Regel).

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
3. ~~Spotify zum Board~~ (im Server, am Board ungetestet), mehrere Räume testen
4. Eigenes Wake-Word
5. Später: Gruppe

## Offene Punkte

- Laufen mehrere Soloist-Instanzen auf einem Host (mDNS, Ports, Schlüssel)? Braucht jede einen eigenen Schlüssel?
- Erlaubt IDA mehrere gleichzeitige Gespräche mit demselben Agenten (Stella)? Das Ticket meldet `busy`, wenn schon zwei laufen.
- Hat das Board einen brauchbaren Referenzkanal für die Echo-Filterung (laut Datenblatt vorgesehen, am Gerät prüfen)?
- Hat das Board eine Klinkenbuchse oder nur den Lautsprecher-Anschluss?
- Wie spricht IDA bei Musikbefehlen den richtigen Raum an?
