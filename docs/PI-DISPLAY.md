# Raum-Station: Wave Board + Raspberry Pi mit Display (Plan)

Stand: 2026-12-06. Erster, einfacher Entwurf. Offene Fragen stehen unten und werden mit Simon geklärt.

## Ziel

Zwei Varianten mit **je eigener Firmware** (zwei Builds aus demselben Code):

- **`ida-board` (nur Board):** spricht direkt mit IDA/ida-server (wie heute).
- **`ida-board-pi` (Board + Pi mit Display):** das Board hängt per USB am Pi und redet nur mit ihm.
  Der Pi ist die lokale Zentrale: Er leitet Board ↔ ida-server weiter, zeigt Uhr und Zustand auf dem
  Display und wird per ida-connect überwacht.

**Flashen und Einstellen immer von Hand**, nie automatisch: Auf der Seite des Pi (und in IDA unter
Einstellungen → Lautsprecher) wählt Simon die Firmware-Variante und Version und startet das Flashen selbst.
Dort liest und ändert er auch WLAN, Server, Raum und Status des Boards.

```
 Board (ESP32-S3) ──USB──► Raspberry Pi 3B+ ──WLAN──► ida-server / IDA
   Wake-Word, Mikro,        ├─ Gateway (/board-Protokoll, wie der Server)
   Lautsprecher, Ring       ├─ Display (Kiosk: Uhr + Rand-Leuchten)
                            ├─ Flasher (esptool, Firmware von GitHub)
                            └─ ida-connect (Überwachung)
```

## Erste Version (Basis)

1. **Gateway auf dem Pi:** spricht das Protokoll aus `ESP32-BOARD.md`, nimmt das Board an und leitet an den
   ida-server weiter. Das Board merkt nicht, ob es mit Pi oder Server redet.
2. **Display:** Vollbild-Seite im Kiosk-Modus (Chromium), reiner Hintergrund schwarz.
   - Ruhezustand: große Uhr im Stil von Android 17 / Material 3 Expressive, weiß auf Schwarz, sonst nichts.
   - Rand des Displays leuchtet wie der LED-Ring: gleiche Farben und Bewegungen je Zustand
     (zuhören, nachdenken, sprechen, Timer-Bogen, Klingeln, stumm). Aus im Zustand `idle`.
   - Nachtmodus: Helligkeit folgt dem `led`-Wert des Servers.
3. **ida-connect** auf dem Pi, damit das Gerät in IDA überwacht werden kann.
4. **SD-Image:** WLAN und Raumname einmal eintragen, der Rest geht von selbst.
5. **Board-Verwaltung vom Pi (manuell):** Web-Oberfläche des Pi (auch aus IDA erreichbar). Dort: Board am USB
   anzeigen, Firmware-Variante/Version wählen (GitHub-Release, vorher geladen und geprüft), auf Knopfdruck
   per esptool flashen, WLAN/Server/Raum lesen und setzen, Logs ansehen. Kein Auto-Update.

## Später

- Firmware `ida-board-pi`: Verbindung zum Pi (erst WLAN, später USB), Pi-Adresse über die Verwaltungsseite setzen.
- Anzeige von Antworttext, Musik (Titel/Cover), Timer, Wetter.
- Anwesenheit per Bluetooth (BLE-Kennung der HA-App) → Raum an IDA melden.
- Audio über USB statt WLAN (nur wenn WLAN zwischen Board und Pi Probleme macht).
- 3D-gedrucktes Gehäuse für Board + Pi + Display.

## Offene Fragen

1. ~~Display~~: Raspberry Pi 7" Touch Display, erste Generation (v1.1, 2015): DSI, 800×480 quer, 10-Punkt-Touch über das Flachbandkabel.
2. Soll der Pi nur weiterleiten (Proxy) oder einen eigenen kleinen ida-server pro Raum laufen lassen?
   Proxy ist einfacher, ein eigener Server bräuchte Spotify (nur amd64) neu.
3. Wie soll `ida-board-pi` in der ersten Version mit dem Pi reden: WLAN zum Pi (einfach) oder gleich per USB-Kabel?
4. Wie sieht der Rand aus: dünne Linie oder breites weiches Leuchten (wie bei Gemini)?
5. Uhr: 24 Stunden, mit Datum und Wochentag?
