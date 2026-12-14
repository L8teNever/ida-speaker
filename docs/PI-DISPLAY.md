# Raum-Station: Wave Board + Raspberry Pi mit Display (Plan)

Stand: 2026-12-06. Ausführlicher Plan, noch nichts gebaut. Entschieden ist alles, was unter „Entscheidungen“ steht; offen sind nur die Punkte ganz unten.

## Ziel

Zwei Varianten mit **je eigener Firmware** (zwei Builds aus demselben Code in `firmware/`):

- **`ida-board`** (nur Board): redet per WLAN direkt mit IDA/ida-server, wie heute.
- **`ida-board-pi`** (Board am Pi): redet **nur per USB-Kabel mit dem Pi**, hat selbst kein WLAN-Streaming.

Der Pi ist die Zentrale des Raums: Er leitet Board ↔ ida-server weiter, zeigt Uhr und Zustand auf dem Display,
wird per ida-connect überwacht und bietet eine Verwaltungsseite (WLAN, Board flashen und einstellen).

```
 Board (ESP32-S3) ──USB──► Raspberry Pi 3B+ ──WLAN──► ida-server (Heimnetz)
  Mikro, Wake-Word,         ├─ pi-station (Rust, ein Programm)
  Lautsprecher, LED-Ring    │    ├─ usb      : Rahmenprotokoll zum Board
                            │    ├─ gateway  : /board-Protokoll zum ida-server (Proxy)
                            │    ├─ display  : Zustand → Framebuffer (Uhr, Rand)
                            │    ├─ admin    : Verwaltungsseite (WLAN, Board, Flashen)
                            │    └─ flasher  : espflash, Firmware aus GitHub-Release
                            ├─ Display: zeichnet direkt in den Framebuffer (kein Browser)
                            └─ ida-connect (Überwachung, Port 1111)
```

## Entscheidungen (von Simon)

- **Display:** Raspberry Pi 7" Touch Display v1.1, DSI, 800×480 quer. Touch läuft über das Flachbandkabel.
- **Pi:** Raspberry Pi 3B+. Software auf dem Pi komplett in **Rust**.
- **Weiterleiten statt eigener Server:** Der Pi spricht das Board-Protokoll zum Board und zum ida-server. Spotify bleibt auf dem Haupt-Server.
- **Board ↔ Pi per USB gleich in Version 1** (kein WLAN-Zwischenschritt).
- **Flashen nur von Hand**, nie automatisch, über die Verwaltungsseite.
- **Uhr:** Stil Android 17 (Material 3 Expressive), weiß auf Schwarz, nichts sonst. Rand: **breites weiches Leuchten**, dieselben Farben und Bewegungen wie der LED-Ring.
- **Einrichten:** Der Pi 3B+ kann sich nicht per USB am PC anmelden. Stattdessen Hotspot und Verwaltungsseite (siehe Phase 5).

## Stand und Entscheidungen vom 2026-12-06 (später)

- **Verwaltungsseite ohne PIN** (nur Heimnetz). Die Seite 1111 von ida-connect behält ihre eigene PIN.
- **Image zuerst:** Damit Simon sofort alles testen kann, gibt es zuerst ein SD-Image (`pi/`, `pi/image/`, Workflow `pi.yml`, Seite `flasher/site/sd.html`) mit `pi-station` v0.1: Status, WLAN, Board lesen/einstellen/flashen (heutiges Zeilenprotokoll aus `usbcfg.c`), Display mit Uhr und Rand-Zuständen (Test-Knöpfe), ida-connect.
- **ida-connect in Health:** wird beim ersten Start mit Internet installiert; Kopplung über Code auf der Verwaltungsseite (der Code gilt nur 10 Minuten und kann nicht im Image stecken); Selbstheilungs-Regeln für `pi-station` und die Verwaltungsseite werden eingetragen. SD-Karte, Temperatur und Unterspannung meldet ida-connect ohnehin an Health.
- **Imager:** `rpi-imager --repo …/pi-latest/os-list.json` zeigt „IDA Station“ mit WLAN-Einstellungen.
- Später: USB-Rahmenprotokoll, Gateway, Hotspot, IDA-Einbindung (wie in den Phasen unten).

## Stand pi-station 0.6.17 (2026-12-07): Antwort-Karten

- Seitenreihenfolge (`pi/src/pages.rs`): Songtext · Spotify · **Uhr** · Timer · Wetter · Kalender · Aufgaben. Die Smart-Home-Favoriten
  kommen mit Wischen von unten nach oben über die Seite; zu mit Wischen nach unten oder nach 2 Minuten ohne Antippen.
- Einstellungen → „Handy in der Nähe“ (`pi/src/phone.rs`): „Handy koppeln“ macht die Station 2 Minuten als
  „IDA Station“ sichtbar, das Handy koppelt in seinen Bluetooth-Einstellungen, der Pi nimmt ohne Code an. Gekoppelt
  kennt er die feste Adresse (die wechselnden Adressen stören nicht). Danach `l2ping` (2 Pakete) alle 12 s, solange es
  da ist (nach einem Aussetzer nach 3 s nachfragen; weg: alle 3 s), dabei Signal per `hcitool rssi`. Reichweite: „Grenze
  hier“ (Signal jetzt − 2), Näher/Weiter, Überall (keine Grenze). „Weg“ nach 2 Fehlschlägen in Folge. Gemerkt in
  `/var/lib/ida/phone`, Zustand in `/api/status` → `phone`.
- Routinen (ab 0.6.24): Die Station meldet `{"type":"presence","present":…,"name":…}` an den Server, bei jeder Änderung
  und nach jedem Verbinden (`welcome`). Die Routinen laufen im Server (`server/src/routines.rs`), eingestellt in IDA
  unter Einstellungen → Lautsprecher → Routinen. „Display aus“ kommt als `{"type":"screen","on":false}`: dunkel bis
  Antippen, bis das Handy wiederkommt oder IDA etwas zeigt; Klingeln weckt immer.
- Begrüßung und Abschied (ab 0.6.25): Geht das Display an, zeigt es kurz „Hallo“ mit sich öffnenden Augen und sanft
  hochfahrender Beleuchtung (`screen::Greet::Hello`, 1,4 s; Antippen, Klingeln oder Gespräch blenden sofort aus). Geht
  es aus, zeigt es „Auf Wiedersehen“ mit sich schließenden Augen und dimmt sanft auf 0 (`screen::Greet::Bye`, 1,5 s).
- Aufgaben (ab 0.6.26, `pi/src/tasks.rs`, `Renderer::set_tasks`): rechts neben dem Kalender, was heute in IDA Tasks dran
  ist (Ansicht `heute`). Antippen hakt ab; die Aufgabe bleibt 12 s ausgegraut stehen, nochmal tippen holt sie zurück.
  „Neu“ öffnet die Tastatur, „Sprechen“ startet ein Gespräch mit IDA wie das Wake-Word (`{"type":"wake"}`). Passen nicht
  alle hin, öffnet „… und N weitere“ die ganze Liste. Neu gefragt wird alle 30 s, solange die Seite zu sehen ist, und
  direkt nach jedem Gespräch. Station → Server: `tasks { action: list | add (q = Titel) | done | undo (id) }`, Antwort
  immer `tasks { tasks: [{id, title, priority, due, overdue, done}], error }`. Der Server fragt IDA Tasks selbst
  (`TASKS_URL`, `TASKS_TOKEN` = `TASKS_IDA_TOKEN`, im Netz von IDA `http://tasks:8000`); Löschen geht von der Station nicht.
- Menü-Stil (ab 0.6.27, `pi/src/menu.rs`): Die Einstellungen sind 10 Kacheln (5 × 2) mit Icons aus Formen, Wert darunter
  und Schalter bei An/Aus (Fotorahmen, Drehen, Board-Licht); Infos (IP, Board, Server …) stehen klein darunter. Jede
  Unterseite hat links oben einen runden Zurück-Pfeil, die Übersicht rechts oben ein rundes X; deutlich nach rechts wischen
  (> 120 px) tippt diesen Knopf. Hauptaktion einer Seite blau, Knöpfe der Kopfzeile als Pille. Playlists: grüner
  Play-Knopf in jeder Zeile (spielt sofort), in einer Playlist oben rechts grün „Abspielen“.
- Lautstärke (ab 0.6.27, `Renderer::volume_hud`): senkrechte Pille am rechten Rand neben den Lautstärke-Ecken, füllt
  sich von unten, Zahl darüber; verdeckt keine Knöpfe oben mehr.
- Kopfzeile (ab 0.6.28, `screen::head_left/head_right`, `Renderer::head_button`): Kalender und Aufgaben
  haben oben denselben Aufbau, ein Pillen-Knopf ganz links, einer ganz rechts (52 px hoch, Icon aus Formen), Titel in der
  Mitte. Antippen in der Kopfzeile gehört dort der Seite, nicht der Ecke für lauter (`screen::in_head`).
- Lautstärke nochmal ändern, während die Anzeige zu sehen ist: sie gleitet nicht neu herein, nur Wert und Zeit
  ändern sich (`show_volume` in main.rs).
- Smart Home (ab 0.6.28): Die Favoriten-Seite zeigt nur noch die Kacheln, ohne Knöpfe. „Geräte & Favoriten“ (Stern,
  Schalten, lang drücken dimmt) und „Favoriten ordnen“ liegen unter Einstellungen → Kachel „Smart Home“ (`Page::Smart`,
  `Action::SmartList` füllt die Liste in main.rs). Zurück führt von der Liste auf diese Unterseite.
- Laufende Playlist (ab 0.6.28): In „Playlists“ ist die Playlist, aus der Spotify gerade spielt, grün umrandet, mit
  grünem Namen, „Läuft gerade“ und Pegel-Balken (`menu::is_playing`). Der Kontext kommt aus dem Web-Player
  (`context.uri` in `server/src/player.html`) über `spotify::Status.context` und die `media`-Nachricht (`context`);
  Lieblingssongs erkennt die Station an `spotify:user:…:collection`.
- Handy weg (ab 0.6.29, `phone::decide`): erst nach mindestens 4 Fehlschlägen in Folge UND 75 s ohne Antwort
  (`AWAY_AFTER`); nach einem Aussetzer wird alle 5 s nachgefragt. Vorher reichten 2 Aussetzer (~5 s), das Nothing Phone
  ließ im Stromsparen aber öfter zwei aus, auch aus 2 m: „weg“/„da“ im Minutentakt, jedes Mal „alles aus“ (10.12.).
  „Wieder da“ bleibt sofort.
- Uhr oben rechts (ab 0.6.28, `Renderer::corner_clock`): Spotify, Songtext, Wetter und Timer zeigen die Uhrzeit an
  derselben Stelle in der Ecke; auf Spotify steht sie nicht mehr über dem Titel, „Playlists“ sitzt links in der Spalte.
- Gedrückthalten auf der Ecke für lauter/leiser (ab 0.6.28): nach 0,45 s alle 0,2 s ein Schritt (±10), bis der Finger
  hochgeht (höchstens 12 Schritte). Dafür meldet `touch::Tracker` jetzt auch das Aufsetzen (`Gesture::Down`); wurde
  dabei verstellt, zählt das Loslassen nicht noch als Antippen.
- Board-Licht (ab 0.6.27, Firmware 0.6.3): Kachel „Board-Licht“ schaltet den LED-Ring aus, den Zustand zeigt dann nur
  der Display-Rand. Gemerkt in `/var/lib/ida/boardlight-off`; der Pi schickt `{"type":"led","off":…}` beim Umschalten
  und alle 5 s ans Board (nach einem Neustart des Boards gleich wieder richtig). Die Firmware hält dafür ein eigenes
  Flag (`board_led_off`), die gemeldete Helligkeit bleibt; antwortet der Pi nicht mehr, geht der Ring wieder an.
- Einstellungen → „Display drehen“ dreht Bild (`Fb::flip`) und Touch (`Gesture::rotated`) um 180°, gemerkt in
  `/var/lib/ida/flip`.
- Solange man mit IDA redet, liegt eine Karte über den Seiten (`pi/src/card.rs`, `Renderer::set_card`): erst das Verstandene
  groß, dann klein oben die Frage und groß die Antwort. Das Rand-Leuchten bleibt. Sie bleibt nach dem Gespräch 4 s
  (nur ein Befehl: 2 s, große Karte: 12 s), Antippen oder Wischen schließt sie.
- Server → Station: `talk { start }`, `talk { turn, heard, answer, waiting }` (höchstens alle 250 ms), `talk { end }`
  (`server/src/card.rs`, aus IDAs Mitschrift).
- Große Karte: IDA-Werkzeug `karte_zeigen` → `card { title, big, lines }` (Ergebnis riesig oder bis zu 6 Zeilen).
- Nachts bleibt das Display aus; eine Karte allein weckt es nicht.

## Stand pi-station 0.6 (2026-12-06, abends)

- **Einstellungen am Display** (`pi/src/menu.rs`): Antippen links unten (120 × 120 px) öffnet ein bildschirmfüllendes Menü,
  nachts erst nach dem Wecken. Übersicht wie auf der Verwaltungsseite (Version, Raum, WLAN, IP, Board, Server, ida-connect,
  Laufzeit/Temperatur), dazu: WLAN suchen und verbinden (Passwort über Bildschirmtastatur, QWERTZ mit Umlauten und
  Sonderzeichen), Raum ändern, Station aktualisieren, Board mit der neuesten Firmware flashen (NVS bleibt), Pi neu starten
  (mit Nachfrage). Ohne Antippen schließt es sich nach 2 Minuten.

## Stand pi-station 0.5 (2026-12-06, abends)

- **Nachtmodus:** 22–7 Uhr ist das Display aus (Hintergrundbeleuchtung 0, Bild schwarz). Antippen weckt es für 5 Minuten
  (jeder weitere Tipp verlängert), der erste Tipp drückt dabei keinen Knopf. Klingelt ein Wecker/Timer, geht es von selbst an.
- **Zuhör-Gesicht (ab 0.6.31):** Ist die Uhr zu sehen und beginnt ein Gespräch, gleitet die Uhr nach links hinaus und das Gesicht aus der Begrüßung kommt von rechts: zuhören = Lächeln, Sprache erkannt = pulsierendes „o“, nachdenken = Augen wandern („Moment …“), sprechen = Mund bewegt sich. Danach gleitet es wieder zurück.
- **IDA weckt das Display:** Werkzeug `bildschirm_anzeigen` (IDA-PA, nur wenn das Ticket `display: true` hat): Server-Nachricht
  `display { until }` (Unix-Sekunden; 0 = wieder normal). Bis dahin bleibt es auch nachts an, danach gilt wieder der Nachtmodus.
  Ist ein **Wecker** gestellt (nachts oder am Abend, klingelt binnen 14 h), schickt der Server `wake { until }` (ab 0.6.30): die Nacht dauert dann bis zur Weckzeit, danach ist das Display normal an.
- **Spotify-Screen:** Spielt Spotify im Raum, zeigt das Display statt der Uhr das Cover groß links, rechts Uhrzeit, Titel,
  Künstler, Fortschritt (läuft auf dem Pi weiter) und Zurück / Play-Pause / Vor. Pausiert bleibt er 10 Minuten stehen.
  Daten: Server-Nachricht `media { running, playing, track, artist, cover, duration_ms, position_ms }` bei jeder Änderung;
  Tippen schickt `media { action: toggle | next | prev }` an den Server. Cover (JPEG von Spotify) lädt der Pi selbst.
- `media` und `display` fängt das Gateway ab (gehen nicht ans Board). Das hello bekommt `screen: true`, daran erkennt der Server die Station.
  Geht nur, solange der Ton über den Pi läuft.
- Touch: evdev direkt (`pi/src/touch.rs`, ft5x06 am offiziellen 7"-Display), Schrift für Titel `GoogleSansFlex-media.ttf`
  (Latin-1 + Latin Extended-A, wght 560, ROND 100).
- **Cloudflare-Netz:** Ist der Pi im WARP-Netz (Schnittstelle `CloudflareWARP`), verbindet das Gateway zuerst `mesh_server`
  (Standard `ws://10.7.0.1:8460/board`, direkt der Speaker-Server), nach 3 Fehlversuchen einmal die öffentliche Adresse.
  Offen: Stella-01 hat noch kein WARP, und das Geräteprofil schließt `10.7.0.0/24` aus.

## Stand pi-station 0.4 / Firmware 0.6 (2026-12-06)

- **Ton über den Pi** (Phase 1 und 2, als Laufzeit-Schalter statt zweiter Firmware): Einstellung `via_pi` auf dem
  Board, Rahmen wie unten (0x01–0x04) plus 0x05 = Zustand/Herzschlag vom Pi (jede Sekunde). Einstellungen bleiben
  Textzeilen, Logs ebenfalls (keine 0x20-Rahmen). Firmware: `linkusb.c`, Pi: `pi/src/gateway.rs` (WebSocket zum Server,
  hello zuerst und nur einmal je Verbindung, neu verbinden bei Board-Neustart) und `pi/src/usb.rs` (Rahmen, Schreib-Thread).
- WLAN-Notbetrieb: ohne Herzschlag vom Pi wechselt das Board nach 60 s ins eigene WLAN, zurück, sobald der Pi sich meldet.
- Verwaltungsseite: Schalter „Ton über den Pi“ (Standard an), Zeile „Ton über den Pi“ in der Übersicht.
- **Ungemessen:** USB-Durchsatz und Aussetzer am echten Board (Phase 0). Getestet nur mit simuliertem Board (pty,
  10 s Ton je Richtung) und Attrappen-Server.

## Stand pi-station 0.3 / Firmware 0.5 (2026-12-06)

- Das Board bleibt im eigenen WLAN (kein USB-Audio, kein Gateway). Über USB laufen nur Einstellungen, Logs und der
  Ring-Zustand (`IDA:{"type":"ring",…}`, siehe `firmware/README.md`). Das Display zeigt damit dasselbe wie der Ring.
- Der USB-Port gehört in `pi-station` einem Thread (`pi/src/usb.rs`): liest ständig, verteilt Antworten und Ereignisse,
  hält die letzten 300 Log-Zeilen des Boards (Verwaltungsseite „Board-Log“) und gibt den Port zum Flashen frei.
- Flashen schreibt immer das ganze Image, normal ohne den NVS-Bereich (0x9000–0xF000): WLAN, Server und Raum bleiben.
  „Alles neu“ schreibt auch den NVS (ohne `erase-flash`, das lief am Pi in einen Timeout).
- Automatisches Einrichten: erneut nach jeder Änderung von Raum/Server/Schlüssel und nach dem Flashen, mit Pausen statt Aufgeben.
- WLAN: Stromsparen aus, Profile geben nie auf. Ohne Netz sucht der Wächter jede Minute neu und verbindet jedes gespeicherte WLAN in Reichweite (nach 5 Min. zusätzlich WLAN aus/an, nach 10 Min. NetworkManager neu); das Systemlog bleibt über Neustarts erhalten.
- Uhr: Google Sans Flex (gerundet, kräftig), Hinweiszeile nur ohne Netzwerk, Hintergrundbeleuchtung nachts gedimmt.

## Phase 0: Klären, bevor Code entsteht

Alles hier ist Lesen oder kleines Testen, nichts Dauerhaftes.

1. **Protokoll aus der Firmware festhalten.** `link.c` (Text-JSON und PCM-Blöcke 20 ms, 16 kHz mono) ist die Vorlage. Der USB-Weg muss genau dieselben Nachrichten tragen (`hello`, `wake`, `button`, `stats`, `welcome`, `state`, `led`, `timer`, `speech`, `stop`, `volume`, `wake` und beide PCM-Richtungen).
2. **USB-Tatsachen am echten Board prüfen** (Pi + Board da):
   - Erscheint das Board als `/dev/ttyACM0`? Bleibt der Name stabil (udev-Regel auf VID:PID `303a:1001`)?
   - Löst das **Öffnen des Ports einen Neustart aus**? Beim USB-Serial-JTAG des ESP32-S3 können DTR/RTS einen Reset auslösen. Port ohne DTR/RTS-Wechsel öffnen und testen.
   - Durchsatz: Mikrofon 32 KB/s hoch und Wiedergabe 32 KB/s runter, gleichzeitig, dazu Steuerzeilen. Das ist für Full-Speed-USB (12 Mbit/s) wenig, aber der Endpunkt hat nur 64-Byte-Pakete: Aussetzer und Latenz messen.
   - Verhalten ohne Host: Das Board darf nicht hängen, wenn kein Pi am Kabel ist oder der Pi neu startet (Sendepuffer läuft über → verwerfen statt blockieren).
3. **Pi-Grundlage:** 64-Bit Raspberry Pi OS Lite (Bookworm), Cross-Ziel `aarch64-unknown-linux-gnu`. Display wird vom System erkannt (`vc4-kms-dsi-7inch`).
4. **Display ohne Browser (entschieden):** Rust zeichnet Uhr und Rand-Leuchten selbst in den Framebuffer (`pi/src/screen.rs`, Schrift Roboto Light eingebettet). Kein Chromium, kein cage.

**Fertig, wenn:** die vier Punkte in einer kurzen Messnotiz stehen und das Rahmenformat unten bestätigt oder angepasst ist.

## Phase 1: Firmware `ida-board-pi` (USB-Transport)

Ziel: Das Board redet über USB dasselbe Protokoll wie über WLAN. Ort: `firmware/main/`.

**Aufbau:** `link.c` ist heute fest an WebSocket gebunden. Neu: ein Transport-Interface mit zwei Umsetzungen, gewählt zur Build-Zeit (`CONFIG_IDA_TRANSPORT_USB`).

- `link.h` bleibt die Schnittstelle (`link_start`, `link_send_json`, `link_send_pcm`, `link_connected`, …). `main.c` ändert sich kaum.
- `link_ws.c` = heutiger Code. `link_usb.c` = neu.
- Im Pi-Build entfällt WLAN-Zwang: kein Setup-Hotspot beim ersten Start. `settings_complete` verlangt dort nur den Raumnamen. WLAN-Stack kann ausgeschaltet bleiben (spart RAM und Strom).

**Rahmenformat (binär, über `usb_serial_jtag`):**

```
0xA5 0x5A | typ (1 B) | länge (2 B, little endian) | Nutzdaten | crc8 (1 B über typ..Nutzdaten)
```

| typ  | Richtung | Inhalt |
|------|----------|--------|
| 0x01 | Board → Pi | JSON-Text (`hello`, `wake`, `button`, `stats`) |
| 0x02 | Pi → Board | JSON-Text (`welcome`, `state`, `led`, …) |
| 0x03 | Board → Pi | Mikrofon-PCM, 640 B (20 ms) |
| 0x04 | Pi → Board | Wiedergabe-PCM, 640 B (20 ms) |
| 0x10 | Pi → Board | Konfig-Befehl (JSON: `get`, `set`, `reboot`), Antwort kommt als 0x11 |
| 0x11 | Board → Pi | Konfig-Antwort (JSON) |
| 0x20 | Board → Pi | Log-Zeile (Text) |

- Bei kaputtem Rahmen (CRC falsch, Länge unmöglich) sucht der Empfänger die nächste Magic-Folge. Kein Absturz, kein Hängen.
- **Logs** laufen als Rahmen 0x20 (`esp_log_set_vprintf`), damit sich Text und Binärdaten nicht mischen. Die alte Zeilen-Konfiguration (`usbcfg.c`, `IDA:{…}`) bleibt im normalen Build wie sie ist; im Pi-Build wird sie durch 0x10/0x11 ersetzt, mit denselben Befehlen und Antworten.
- **Verbunden** heißt: In den letzten 3 s kam ein Rahmen vom Pi (der Pi schickt alle 1 s einen leeren Herzschlag-Rahmen 0x02 `{"type":"ping"}`). Ohne Pi zeigt das Board den Zustand „nicht verbunden“ am Ring und lässt die Wiedergabe in Ruhe.
- **Sendeseite des Boards:** eigene Queue, wenn voll → Mikrofon-Rahmen verwerfen, Steuer-JSON nie.
- `hello` bekommt `transport:"usb"` und `fw`-Variante, damit Pi und Server die Variante kennen.
- Build-Ziele: `idf.py` mit zweiter sdkconfig (`sdkconfig.pi.defaults`), Ergebnis `ida-board-pi-<version>`; die CI baut beide und hängt beide an das GitHub-Release. `flasher/pack-firmware.sh` bekommt einen Parameter für die Variante.

**Fertig, wenn:** Ein Test am Rechner (Python-Skript oder `pi-station` im Testmodus) per USB das Board anspricht, Mikrofon-PCM bekommt und gespeicherte PCM-Dateien auf dem Lautsprecher hörbar abspielt, ohne Aussetzer über 10 Minuten.

## Phase 2: `pi-station` (Rust, Ordner `pi/`)

Ein Cargo-Paket mit einem Programm (`tokio`), neben dem alten `src/` im Wurzelordner, das erst ersetzt wird, wenn die Station läuft. Eigener Ordner `pi/`, eigenes `Cargo.toml`, eigenes CI.

Module:

1. **`usb`** – öffnet den Port (`tokio-serial`, ohne DTR/RTS-Toggle), liest und schreibt Rahmen, erkennt Abstecken und Wiederanstecken selbst und verbindet neu. Gibt das Board-Ereignis `Verbunden/Getrennt` weiter. Muss den Port **freigeben können**, wenn das Flashen läuft.
2. **`gateway`** – pro Board ein WebSocket zu `ws://<server>:8080/board` (Adresse aus `ida.toml`). Reicht JSON und PCM in beide Richtungen 1:1 durch, sendet das `hello` des Boards mit `id`, `name` (Raum) und `token`. Fällt der Server aus: neu verbinden mit Wartezeit, Board bekommt `state:"idle"` und der Ring zeigt „keine Verbindung“ (neuer Zustand `offline` nur lokal, ohne das Protokoll des Servers zu ändern). Mitschnitt des Zustands (`state`, `led`, `timer`, `speech`, `volume`) für das Display.
3. **`display`** – eigener Thread in `pi-station` (`screen.rs`): zeichnet Uhr und Rand-Leuchten direkt in den Framebuffer; der Zustand kommt aus dem Gateway (vorerst Test-Knöpfe).
4. **`admin`** – Verwaltungsseite auf Port 8081 (Passwort/PIN, siehe offene Fragen). REST-Endpunkte unter `/api/…` (Status, WLAN, Board, Flashen, Logs). Dieselbe Seite wird später aus IDA erreichbar (Phase 6).
5. **`flasher`** – `espflash` (als Bibliothek, sonst als Programm im Image). Lädt die Firmware-Pakete eines GitHub-Releases (Name, Version, SHA-256 aus dem Release), speichert sie in `/var/lib/ida/firmware/`, prüft die Summe und flasht **nur auf Knopfdruck**. Ablauf: Gateway stoppt den USB-Port → Board in den Download-Modus (per USB-Serial-JTAG-Reset, ohne BOOT-Taste) → schreiben → Reset → Port wieder öffnen → `get` abfragen und Version vergleichen. Option „Alles neu“ löscht auch die Einstellungen, ohne sie bleiben sie erhalten (wie bei `flasher/`).
6. **`wifi`** – ruft `nmcli` auf (NetworkManager, schon im Raspberry Pi OS): Netze suchen, verbinden, Hotspot an/aus. Kein eigener WLAN-Code.
7. **`config`** – `/etc/ida/ida.toml` (Raum, Server, Schlüssel, Display-Optionen, Hotspot-Name), Vorbelegung aus `/boot/firmware/ida.toml` beim ersten Start.
8. **`status`** – sammelt Zustand für Verwaltungsseite und ida-connect: Board verbunden, Firmware-Version, Server verbunden, WLAN-Stärke, CPU-Temperatur, Unterspannung (`vcgencmd get_throttled`).

Tests: `cargo test` mit einem **simulierten Board** (Pseudo-Terminal `pty`, das Rahmen spricht) und dem Server aus `server/` oder einem Attrappen-Server. So läuft alles ohne Hardware. Für `usb` extra: kaputte Rahmen, halbe Rahmen, Abziehen mitten im Strom.

**Fertig, wenn:** Mit simuliertem Board und echtem ida-server geht ein ganzes Gespräch durch (`wake` → Ticket → Stimme zurück → `idle`), und beim Abziehen des Boards beendet der Pi das Gespräch sauber.

## Phase 3: Display

Ziel: schwarzes Vollbild, 800×480, 60 fps.

- **Ausgabe:** `pi-station` schreibt direkt nach `/dev/fb0` (KMS-Emulation), Textkonsole aus (`KD_GRAPHICS`), kein Cursor, `consoleblank=0`. Nur das Leuchtband wird je Bild neu gezeichnet (30 fps), im Ruhezustand nur beim Minutenwechsel.
- **Uhr (`idle`):** große Zeit in der Mitte, weiß auf Schwarz, 24 Stunden, Schrift im Android-17-Stil (Variable Font wie *Google Sans Flex* oder offene Alternative wie *Roboto Flex*, im Programm eingebettet). Keine Sekunden, kein Datum, kein sonstiger Text. Bei Unklarheit zu Datum/Wochentag siehe offene Fragen.
- **Rand-Leuchten:** breites weiches Leuchten (≈ 40–60 px), außen hell, nach innen auslaufend. Umsetzung mit `conic-gradient` plus Maske und `filter: blur`, nur `transform`/`opacity` animieren (leicht für den Pi 3B+). Farben und Bewegungen wie der Ring der Firmware (`board.c`): 

  | Zustand | Rand |
  |---------|------|
  | `idle` | aus |
  | `muted` | wie Ring (stumm) |
  | `connecting` | wie Ring |
  | `listening` | wie Ring; bei `speech on` blau |
  | `talking` | wie Ring (atmend) |
  | `ringing` | wie Ring (blinkend) |
  | `timer` | Bogen füllt sich um den Rand und zählt herunter wie der Ring |
  | `offline` (neu, nur Display) | schwaches, langsames Pulsieren |

  Die genauen Farbwerte und Takte werden **aus `board.c` übernommen** (Tabelle wird in dieser Phase ausgefüllt), damit Ring und Display nie auseinanderlaufen.
- **Helligkeit:** folgt `led` (Nachtmodus 22–7 Uhr, 10 %). Zusätzlich dimmt die Display-Hintergrundbeleuchtung (`/sys/class/backlight/…`) in der Nacht.
- **Touch:** weckt nachts das Display (5 Minuten) und bedient den Spotify-Screen (siehe Stand 0.5).
- **Einrichtungsmodus:** Ohne WLAN zeigt das Display Hotspot-Name und QR-Code der Verwaltungsseite.
- **Lasttest:** 30 Minuten Dauerbetrieb, CPU unter 60 %, kein Speicherwachstum, Temperatur unter 70 °C.

**Fertig, wenn:** Uhr und alle Rand-Zustände laufen im Browser am PC (mit Zustands-Simulator) und auf dem echten Display ohne Ruckeln.

## Phase 4: Verwaltungsseite (Pi)

Einseitige Web-Oberfläche, vom Handy aus bedienbar.

- **Übersicht:** Pi (WLAN, Temperatur, Unterspannung, Laufzeit), Board (verbunden, ID, Firmware-Variante und -Version, Raum), Server (verbunden/Fehler).
- **WLAN:** Netze suchen, auswählen, Passwort eingeben, verbinden. Anzeige des aktuellen Netzes, vergessen/neu.
- **Board:** Raum, Server, Schlüssel lesen und setzen (0x10 `get`/`set`), Neustart, Pegel aus `stats` anzeigen (Fehlersuche).
- **Firmware:** Liste der Releases von GitHub (Variante `ida-board` und `ida-board-pi`, Version), „Herunterladen“, „Flashen“ (Bestätigung, Fortschritt, Ergebnis), „Alles neu“ als Haken.
- **Logs:** Live-Ansicht der Board-Logs (0x20) und der Pi-Dienste.
- **System:** Pi neu starten, `pi-station` aktualisieren (von Hand, wie bei ida-connect), Raum und Hotspot-Name ändern.

**Fertig, wenn:** Alle Punkte vom Handy aus gehen, ohne SSH.

## Phase 5: Image und Ersteinrichtung

- **Image bauen:** GitHub Action erzeugt aus Raspberry Pi OS Lite (arm64) per Skript ein fertiges `.img.xz`: `pi-station`, `ida-connect` (per `install.sh` von GitHub, **ohne** Kopplung), `espflash`, udev-Regel, Systemdienste, Display-Overlay, NetworkManager, deaktivierte Dienste, die wir nicht brauchen. Hochgeladen ans GitHub-Release.
- **Vorab-Einstellungen:** Datei `ida.toml` auf der Boot-Partition (WLAN, Raum, Server). Ist sie da, verbindet der Pi sofort.
- **Hotspot:** Findet der Pi in 60 s kein bekanntes WLAN, macht er `IDA-Pi-XXXX` auf (NetworkManager-Hotspot) und zeigt Name und QR auf dem Display. Man öffnet die Verwaltungsseite auf `http://10.42.0.1`, wählt das WLAN, trägt Raum ein. Danach geht der Hotspot aus. Hotspot gibt es nur im Einrichtungsmodus, nie im Normalbetrieb.
- **SD-Karte „aus IDA“:** Ein Browser kann Karten nicht sicher beschreiben. Darum bietet IDA unter Einstellungen → Lautsprecher einen **Download-Knopf** zum Image, dazu die Anleitung mit dem Raspberry Pi Imager (dort lassen sich WLAN und Hostname auch gleich eintragen). Das Image prüfen wir per SHA-256.
- **ida-connect:** Beim ersten Start erscheint die Kopplung wie üblich über Seite 1111 mit PIN. Danach taucht der Pi in IDA Health als Gerät auf.
- **Erste-Hilfe:** Hält man die Taste am Board 8 s (heute: Setup), startet es im Konfigurationsmodus (Pi-Build: meldet nur „nicht eingerichtet“ am Ring).

**Fertig, wenn:** Eine frisch beschriebene Karte startet auf einem frischen Pi 3B+, Hotspot erscheint, WLAN-Eingabe klappt, das Display zeigt die Uhr, ohne SSH und ohne Tastatur.

## Phase 6: Einbindung in IDA

Die IDA-Seite (Einstellungen → Lautsprecher) liegt **nicht in diesem Repo**; dort entsteht nur Code, wenn wir ihn dort ändern. Geplant:

- Neue Liste „Stationen“ (Raum, Pi online, Board-Firmware, Version, Verbindung), erzeugt aus dem, was die Pis melden.
- **Weg zum Pi:** Der Pi öffnet **ausgehend** eine Verbindung zum ida-server (`/station`) und meldet Status. Befehle (Flashen starten, Einstellungen setzen, Logs) laufen über diese Verbindung. So braucht der Pi keinen offenen Port und keine Tunnel-Regel. Die Verwaltungsseite im Pi bleibt zusätzlich im Heimnetz erreichbar.
- **Alternative:** Über den vorhandenen ida-connect-Kanal. Entscheiden wir, sobald ich das ida-connect-Protokoll angesehen habe (offene Frage unten).
- Image-Download-Knopf wie in Phase 5.

**Fertig, wenn:** In IDA sieht man den Pi und das Board, kann Raum/Server setzen und eine Firmware flashen.

## Phase 7: Zusammenspiel und Abnahme

- Test am echten Gerät: Wake-Word → Gespräch → Antwort → Ring und Rand synchron; Timer; Wecker (`ringing`); „Stopp“; stumm; Lautstärke; Spotify-Musik unter der Stimme.
- Störfälle: Pi neu starten (Board kommt wieder), Board abziehen/anstecken, WLAN weg, ida-server neu starten, Unterspannung.
- Dauerlauf 24 Stunden: Speicher, Temperatur, USB-Aussetzer (Zähler in `stats`).
- Dokumentation: `pi/README.md`, `docs/ESP32-BOARD.md` (neuer Abschnitt „Board am Pi“), `firmware/README.md` (zwei Varianten).

## Reihenfolge

1. Phase 0 (am Gerät messen) → 2. Phase 1 (Firmware USB) und 2 (`pi-station`) parallel, ersterer Test mit `pty` → 3. Phase 3 (Display) → 4. Phase 4 (Verwaltung) → 5. Phase 5 (Image) → 6. Phase 6 (IDA) → 7. Phase 7.

Mindestens brauchbar nach Phase 1–3: Board am Pi, Gespräch läuft, Display zeigt Uhr und Rand.

## Risiken

- **USB-Reset beim Öffnen** und das Teilen des einen Ports für Logs, Daten, Konfig und Flashen. Gegenmaßnahme: Rahmenprotokoll, Port nur im `usb`-Modul, Flasher bekommt Port exklusiv.
- **USB-Aussetzer unter Last** (Mikrofon + Wiedergabe gleichzeitig). Gegenmaßnahme: Puffer und Verwerfen-Regel, Messung in Phase 0 und 7. Fällt es durch, bleibt WLAN als zweiter Transport möglich, weil `link.h` beide Umsetzungen trägt.
- **Framebuffer-Zeichnen auf dem Pi 3B+:** reine CPU, 30 fps nur im Leuchtband. Gegenmaßnahme: weniger Bilder pro Sekunde, wenn es nicht flüssig ist.
- **Strom:** Pi + Display + Board brauchen ein gutes Netzteil (mindestens 2,5 A). Anzeige von Unterspannung in der Verwaltung.
- **Ungetestete Firmware:** Die bestehende Firmware ist noch nicht ausführlich am Gerät getestet. Fehler dort sehen wir erst am Board.
- **Zwei Firmwares:** Doppelter Testaufwand. Gegenmaßnahme: ein Code, ein Transport-Schalter, beide in der CI.

## Offene Fragen

1. ~~Schutz der Verwaltungsseite~~: keine PIN.
2. **Datum auf der Uhr:** nur Uhrzeit oder auch Wochentag und Datum darunter? (Entwurf: nur Uhrzeit.)
3. **Weg IDA ↔ Pi:** eigene Verbindung zum ida-server (`/station`) oder über ida-connect?
4. **Anzahl Boards pro Pi:** Entwurf: genau eins. Mehr wäre später möglich.
5. **Bildschirm-Drehung:** quer (Standard). Hochkant nur auf Zuruf.
6. **Zweites Board-Display:** Soll das Touch-Display später auch Tippen nutzen (Timer, Musik, Stumm)? Hier erst einmal nicht.
