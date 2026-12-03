# ida-server

IDA fürs Zuhause: nimmt Sprach-Boards (ESP32) per WebSocket entgegen, **ein Raum pro Board, alle in einem Programm**.
Wake-Word und Echo-Filter machen die Boards selbst. Hier laufen das Gespräch mit IDA, Timer und die Website.
Kein Passwort: wer im Heimnetz ist, darf zugreifen.

```sh
docker compose up -d        # Website: http://<server>:8080
```

1. Auf der Website IDA-Adresse und Schlüssel eintragen (oder `IDA_URL` / `IDA_DEVICE_KEY` setzen).
2. Boards verbinden sich mit `ws://<server>:8080/board`; jedes neue Board bekommt einen Raum.
3. Pro Raum den Gerätenamen prüfen: er muss in `VOICE_DEVICES` von IDA stehen.

Protokoll und Plan: [`../docs/ESP32-BOARD.md`](../docs/ESP32-BOARD.md). Tests: `cargo test` (simuliertes Board gegen gespieltes IDA).
Firmware für die Boards: [`../firmware/`](../firmware/README.md).
Spotify: Auf der Website einmal „Bei Spotify anmelden“ (Premium nötig). Danach erscheint jeder Raum in der Spotify-App
als eigener Lautsprecher mit seinem Namen, und IDA kann dort Musik starten, anhalten und lauter/leiser machen.
Die Musik geht in 16 kHz mono zum Board (Sprachqualität) und wird während eines Gesprächs leiser.
