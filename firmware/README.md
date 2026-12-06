# ida-board – Firmware für das Waveshare ESP32-S3-AUDIO-Board

Das Board ist Ohr und Mund für den `ida-server` (Ordner `../server`). Es hört auf das Wake-Word, filtert das
Echo des eigenen Lautsprechers heraus, schickt das Mikrofon zum Server und spielt die Antwort ab.
Gespräch, Timer und Einstellungen liegen auf dem Server.

## Aufspielen (ohne Werkzeuge)

**Am einfachsten übers Handy:** Container `ida-board-flasher` starten (Ordner `../flasher`), Seite in Chrome auf Android öffnen,
Board per USB-C anstecken, „Verbinden“, „Installieren“. Die Firmware ist schon auf der Seite. Details in `../flasher/README.md`.

Oder per Hand:

1. Image holen: `ida-board-full.bin` aus dem GitHub-Release (Tag `fw-v…`) oder aus dem Artefakt des
   Workflows „Firmware (ida-board)“.
2. Board per USB-C an den PC, in Chrome oder Edge https://espressif.github.io/esptool-js/ öffnen,
   „Connect“, Adresse **0x0**, Datei `ida-board-full.bin`, „Program“.
   Klappt die Verbindung nicht: BOOT-Taste halten, RESET drücken, BOOT loslassen.
3. Mit esptool geht es auch: `esptool.py --chip esp32s3 write_flash 0x0 ida-board-full.bin`

Das Image enthält alles: Bootloader, Partitionen, Programm und Wake-Word-Modell.

## Einrichten

Beim ersten Start (lila LEDs) macht das Board einen offenen Hotspot **IDA-Board-XXXX** auf.
Handy verbinden, die Einstellungsseite öffnet sich (sonst http://192.168.4.1):

- WLAN und Passwort
- Server: IP des Servers, z. B. `192.168.178.10` (Port 8080 ist Standard) oder `192.168.178.10:8081`.
  Übers Internet die ganze Adresse, z. B. `wss://ida.kulbarts.com/api/v1/speaker/board` (verschlüsselt, Zertifikat wird geprüft).
- Schlüssel: nur nötig, wenn der Server mit `BOARD_TOKEN` läuft (Betrieb übers Internet). Im Heimnetz leer lassen.
- Raum: Name für dieses Board, z. B. `Küche`. Der Server legt den Raum beim ersten Verbinden an und erkennt das Board
  danach an seiner MAC. Umbenennen geht danach auf der Server-Website.

Später wieder ins Setup: mittlere Taste **8 Sekunden** halten (oder beim Einschalten gedrückt halten).
Klappt das WLAN mit neuen Einstellungen nicht innerhalb von 2 Minuten, geht das Board von selbst zurück ins Setup.
Fällt das WLAN später aus, versucht es das Board einfach weiter.

Mehrere Boards: einfach jedes genauso einrichten, jedes wird ein eigener Raum. Kein Passwort, kein Token.

## Bedienung

Ohne Gespräch startet **jede Taste** (außer RESET) ein Gespräch, genau wie das Wake-Word. Ist das Board stumm,
schaltet der erste Druck nur den Ton wieder ein.

| Taste | kurz, ohne Gespräch | kurz, im Gespräch | lang (1 s) |
| --- | --- | --- | --- |
| links (EXIO 9) | sprechen | lauter | – |
| Mitte (EXIO 10) | sprechen / Stumm aus | Gespräch beenden | stumm an/aus (8 s: Setup) |
| rechts (EXIO 11) | sprechen | leiser | – |
| BOOT (GPIO 0) | sprechen | Gespräch beenden | – |

Ohne Server-Verbindung ändern links und rechts die Lautstärke direkt am Board. Die Lautstärke außerhalb
eines Gesprächs stellst du auf der Server-Website ein.

Welche Taste wo sitzt, ist aus dem Waveshare-Beispiel übernommen und am Gerät noch zu prüfen.

LED-Ring: aus = wartet aufs Wort · blau atmend = Mikrofon offen, du kannst sprechen (auch wenn IDA auf deine Antwort wartet, ab 0.4.9) · blau fest = hört dich gerade sprechen · orange kreisend = IDA denkt nach (ab 0.4.7) · grün pulsierend = IDA spricht ·
gelb = stumm · lila = Setup · weiße Balken = Lautstärke · weißer Lauf-Punkt = verbindet gerade.

Auto-Lautstärke (ab 0.4.8): Das Board misst, wie laut du sprichst, und schließt daraus grob auf die Entfernung. Sprichst
du leise oder aus der Ferne, antwortet IDA lauter (bis ×1,5 deiner eingestellten Lautstärke), stehst du nah oder sprichst
laut, leiser (bis ×0,6). Nach dem Gespräch gilt wieder die eingestellte Lautstärke. Referenz und Grenzen stehen als
`VOICE_*` oben in `main/main.c`.

Laute Umgebung (ab 0.4.8): Läuft im Raum eine Unterhaltung oder woanders Musik, erkennt das Board das im Leerlauf und
macht das Wake-Wort für diese Zeit empfindlicher (wie bei Musik vom Board selbst, drei Stufen). Wird es wieder ruhig,
gilt die normale Empfindlichkeit. Schwellen: `NOISE_*` oben in `main/audio_in.c`.

Timer: Läuft ein Timer, dreht sich ein türkiser Bogen um den Ring. Anfangs ist er fast der ganze Ring und dreht sich
ganz langsam, mit der Zeit wird er kürzer und schneller, zum Schluss rast nur noch eine einzelne LED herum. Stumm zählt
er in Gelb herunter. Ist er fertig, blinkt der ganze
Ring türkis, bis man ihn ausmacht („Computer“ oder eine Taste, danach sagt das Board „Wecker ist aus.“ bzw.
„Timer ist aus.“). Wecker zeigen keinen Countdown, sie blinken nur beim Klingeln.

**Rot heißt immer Fehler**, sonst ist nichts rot. Die Zahl der roten LEDs sagt, was los ist. Langsam blinkend: das Board
versucht es weiter von selbst. Schnell blinkend: eine Einstellung ist falsch, du musst etwas ändern.

| Ring (rot) | Bedeutung |
|---|---|
| 1 LED, langsam | WLAN nicht gefunden oder weg (Name falsch, zu weit weg, Router aus) |
| 1 LED, schnell | WLAN-Passwort falsch |
| 2 LEDs, langsam | Server oder Internet nicht erreichbar |
| 3 LEDs, schnell | Server lässt das Board nicht rein (Adresse oder Schlüssel falsch) |
| 4 LEDs, langsam | Board-Speicher voll, Verbindung startet nicht |

Kurz „verbindet gerade“ ist kein Fehler (weißer Lauf-Punkt). Klappt es 15 s lang nicht, zeigt der Ring 1 bzw. 2 rote LEDs.

Das Board gibt nie auf: Bricht WLAN oder Server weg, verbindet es alle paar Sekunden neu. Hängt das WLAN länger als
45 s, stößt es die Verbindung neu an. Ist es 3 Minuten ohne Server, startet es neu (Lautstärke, Stumm und Timer kommen
danach wieder vom Server). Bei mehreren Zugangspunkten (Repeater, Mesh) nimmt es den stärksten.

## Wake-Word

Standard ist **„Computer“** (fertiges WakeNet-Modell von Espressif). Andere fertige Wörter (z. B. „Jarvis“, „Alexa“, „Hi ESP“,
„Hey Willow“, „Sophia“) gibt es in `idf.py menuconfig` → *ESP Speech Recognition* → *Load Wake Word Model*.
Dort genau eins auswählen, `CONFIG_SR_WN_WN9_COMPUTER_TTS` in `sdkconfig.defaults` entsprechend ersetzen, neu bauen.

**„Hey / Okay / Hallo Stella“ (eigenes Wort, ab 0.4.6):** Selbst trainiert mit microWakeWord (`../tools/wakeword`),
Modell in `models/stella.tflite`. Es läuft in `main/own_wake.cpp` zusätzlich zu „Computer“ auf demselben echo-gefilterten
Mikrofon, beide Wörter wecken das Board. Im Log steht dann `Wake-Word erkannt (eigenes)`, in den Mikrofon-Werten
`own_wakes` (Treffer), `own_peak` (höchster Wert in %, -1 = Modell nicht geladen) und `own_us` (Rechenzeit).
Schwelle: 0,90, beim Bauen änderbar mit `-DIDA_OWN_WAKE_CUTOFF=…`; die Empfindlichkeit der Server-Website gilt für beide Wörter.
Ohne `models/stella.tflite` wird ohne eigenes Wort gebaut.

**Weitere Verfahren:** Die Erkennung steckt hinter `main/wake.h`. Ein neues Verfahren (z. B. ein selbst trainiertes
Wort mit microWakeWord/TFLite) bekommt eine eigene Datei `main/wake_<name>.c` mit denselben sechs Funktionen und einen
Eintrag in der Auswahl *IDA Board → Wake-Word-Erkennung* (`Kconfig.projbuild`). Mikrofon-Kette, Echo-Filter und
Server-Anbindung bleiben unverändert. Das Modell kann dann in die `model`-Partition (6 MB) oder ins Programm.
Mit *Keins* geht es nur per Taste oder Server-Website.

## Bauen

ESP-IDF 5.5:

```sh
cd firmware
idf.py set-target esp32s3
idf.py build
idf.py merge-bin -o ida-board-full.bin   # → build/ida-board-full.bin
idf.py -p /dev/ttyACM0 flash monitor     # direkt aufspielen und Log ansehen
```

WLAN, Server und Raum lassen sich auch fest einbauen: `idf.py menuconfig` → *IDA Board*. Dann entfällt das Setup.

## Aufbau

| Datei | Aufgabe |
| --- | --- |
| `main/main.c` | Zustände vom Server, Tasten, LEDs, wann das Mikrofon offen ist |
| `main/board.c` | Pins, Codecs (ES7210, ES8311), Verstärker (EXIO 8), Tasten, LED-Ring |
| `main/audio_in.c` | Echo-Filter und Mikrofon-Bündelung (esp-sr AFE, Referenz = Lautsprecher-Ausgang) |
| `main/wake*.{h,c}` | austauschbare Wake-Word-Erkennung |
| `main/player.c` | Wiedergabepuffer (2 s, 150 ms Vorlauf), spielt sonst Stille |
| `main/link.c` | WebSocket `/board` zum Server, verbindet sich selbst neu |
| `main/net.c` | WLAN und Setup-Hotspot |
| `partitions.csv` | zwei App-Plätze (für spätere Updates übers Netz) und 6 MB für Modelle |

Protokoll: siehe `../docs/ESP32-BOARD.md`.

## Noch nicht am Gerät getestet

Gebaut ist alles, das Board ist aber noch nicht da. Zu prüfen: Tasten-Zuordnung, Farbreihenfolge der LEDs,
Mikrofon-Pegel (`MIC_GAIN_DB` in `board.c`), ob der Echo-Filter die Referenz sauber bekommt, und ob das Wake-Word
bei laufender Antwort zuverlässig reagiert.

Wenn es hakt, zuerst hier schauen (serieller Monitor, `idf.py monitor`):
- Verbindet sich das Board etwa alle 5 s neu, kommt `hello` nicht rechtzeitig beim Server an (wird im
  `CONNECTED`-Ereignis in `link.c` gesendet).
- Klingt das gestreamte Mikrofon schlecht, liegt es evtl. daran, dass schon bei `WAKENET_DETECTED` gestreamt wird
  statt erst nach `WAKENET_CHANNEL_VERIFIED` (`wake_wakenet.c`).

## Einstellungen und Zustand per USB (Zeilenprotokoll)

Über das USB-Kabel (USB-Serial-JTAG, 115200) versteht das Board JSON-Zeilen (`firmware/main/usbcfg.c`):
`{"cmd":"get"}`, `{"cmd":"scan"}`, `{"cmd":"set",…}` und `{"cmd":"reboot"}`. Antworten kommen als Zeile `IDA:{json}`,
alles andere auf der Leitung sind Logs.

Ab Firmware 0.5 meldet das Board von sich aus den Zustand des LED-Rings, bei jeder Änderung und alle 5 s:

```
IDA:{"type":"ring","mode":"thinking","level":100,"volume":70,"timer_left_ms":0,"timer_total_ms":0}
```

`mode` ist `idle`, `listening`, `speech`, `thinking`, `talking`, `ringing`, `muted`, `connecting`, `offline`, `volume`
oder `setup`; `level` ist die Ring-Helligkeit (Nachtmodus). Die IDA Station (`pi/`) zeigt damit dasselbe auf dem Display.

Start-Wächter: Hängt das Anlegen der Mikrofon-Kette (esp-sr) länger als 25 s, startet das Board neu; nach zwei Hängern in
Folge startet es einmal ohne Mikrofon (nur Tasten), damit WLAN und Server trotzdem laufen.

## Ton über den Pi (ab Firmware 0.6)

Mit der Einstellung `via_pi` (per USB: `{"cmd":"set","via_pi":true}`, die IDA Station setzt sie selbst) läuft alles
über das USB-Kabel zum Pi statt über das WLAN des Boards: Mikrofon, Wiedergabe und dieselben JSON-Nachrichten wie über
den WebSocket. Der Pi reicht sie an den Server weiter. Rahmenformat in `main/linkusb.h`; Einstellungen, Ring-Meldungen
und Logs bleiben Textzeilen auf derselben Leitung.

- Das Board braucht dann kein eigenes WLAN und keinen Server-Eintrag.
- Kommt eine Minute lang kein Herzschlag vom Pi (abgesteckt, Station aus), startet das Board einmal im
  WLAN-Notbetrieb (nur wenn ein WLAN eingetragen ist). Meldet sich der Pi wieder, geht es zurück in den Pi-Betrieb.
- `get` meldet `via_pi` (Einstellung) und `transport` (`usb` oder `wlan`, was gerade läuft).
