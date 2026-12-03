# ida-board-flasher – Firmware übers Handy aufspielen

Kleiner Container mit einer Webseite, auf der die passende Board-Firmware schon liegt.
Handy (Android, Chrome) per USB-C-Kabel ans Board, Seite öffnen, „Verbinden“, „Installieren“. Fertig.

## Starten

```sh
cd flasher
docker compose up -d
```

Image: `ghcr.io/l8tenever/ida-board-flasher` (`latest` = Stand von main, `0.1.0` usw. = Firmware-Release).
Die CI baut es bei jeder Firmware-Änderung neu, mit genau dieser Firmware drin.

## Wichtig: https

Chrome gibt USB nur auf **sicheren Seiten** frei. Die Seite zeigt oben, ob es klappt („USB bereit“).
Drei Wege, vom saubersten zum einfachsten:

1. **Cloudflare-Tunnel** auf `http://<server>:8090`, z. B. als `flash.kulbarts.com`: echtes Zertifikat, keine Warnung.
2. **https im Heimnetz:** `https://<server-ip>:8443` öffnen und die Zertifikatswarnung einmal wegklicken
   („Erweitert“ → „Weiter zu …“). Ob Chrome auf Android USB danach freigibt, ist nicht getestet: die Seite sagt es dir.
3. **Chrome-Flag:** am Handy `chrome://flags` → „Insecure origins treated as secure“ → `http://<server-ip>:8090`
   eintragen, Chrome neu starten.

## Installieren

- Ohne Haken bei **„Alles neu“** bleiben WLAN, Server und Raum erhalten (Update).
- Mit Haken wird alles gelöscht, danach das Board neu einrichten (lila, Hotspot `IDA-Board-XXXX`).
- Klappt das Verbinden nicht: BOOT halten, RESET drücken, BOOT loslassen, nochmal „Verbinden“.

## Technik

- `site/`: Seite (`index.html`, `app.js`) und esptool-js 0.7.1 + web-serial-polyfill 1.0.15 (fest im Image, kein CDN).
- Am PC nutzt die Seite Web Serial, auf Android WebUSB über den Polyfill. Das Board hat USB direkt am ESP32-S3,
  das passt dazu.
- `pack-firmware.sh <firmware/build> site/fw [Version]` legt die Firmware-Teile laut `flasher_args.json` ab
  (Bootloader, Partitionen, OTA-Daten, Programm, Wake-Word-Modell). Die NVS-Einstellungen werden nicht überschrieben.
- Lokal bauen: `idf.py build` in `firmware/`, dann `./pack-firmware.sh ../firmware/build site/fw` und `docker build .`

**Noch nicht getestet:** mit einem echten Board und Android-Handy (Board ist noch nicht da).

## Einstellungen per USB

Unter „Einstellungen per USB“ liest die Seite die Einstellungen übers Kabel vom Board und schreibt sie zurück: WLAN (mit Suche), Passwort, Server, Schlüssel und Raum. Den Hotspot braucht man dann nicht. Die Firmware-Seite dazu steht in `firmware/main/usbcfg.c`.

Vorgaben für Server und Schlüssel kommen aus den Umgebungsvariablen `BOARD_SERVER` und `BOARD_TOKEN` des Containers. `board-config.sh` schreibt sie beim Start nach `/board-config.json`, ins öffentliche Image kommen sie nie. Der Schlüssel ist damit für jeden lesbar, der die Seite öffnen kann. Setz ihn deshalb nur, wenn die Seite geschützt ist, also im Heimnetz oder hinter Cloudflare Access. Ohne die Variablen bleiben die Felder leer.
