# ida-server

IDA fürs Zuhause: nimmt Sprach-Boards (ESP32) per WebSocket entgegen, **ein Raum pro Board, alle in einem Programm**.
Wake-Word und Echo-Filter machen die Boards selbst. Hier laufen das Gespräch mit IDA und die Timer.
Eine eigene Website gibt es nicht: Eingestellt wird in IDA unter **Einstellungen → Lautsprecher** (IDA braucht dafür
`SPEAKER_URL`, die interne Adresse dieses Servers). Die Schnittstelle `/api/…` hat kein Passwort und gehört nur ins interne
Netz; ins Internet darf nur `/board`.

```sh
docker compose up -d        # Port 8080: /board für die Boards, /api/… für IDA
```

1. In IDA (Einstellungen → Lautsprecher) IDA-Adresse und Schlüssel eintragen (oder `IDA_URL` / `IDA_DEVICE_KEY` setzen).
2. Boards verbinden sich mit `ws://<server>:8080/board`; jedes neue Board bekommt einen Raum.
3. Pro Raum den Gerätenamen prüfen: er muss in `VOICE_DEVICES` von IDA stehen.

Protokoll und Plan: [`../docs/ESP32-BOARD.md`](../docs/ESP32-BOARD.md). Tests: `cargo test` (simuliertes Board gegen gespieltes IDA).
Firmware für die Boards: [`../firmware/`](../firmware/README.md).
Spotify (librespot): eingebaut, aber ohne Anmeldung aus. librespot bekommt seit 2026 von Spotify keine Audio-Schlüssel
mehr (siehe Pi-Version, dort Soloist). Die Anmeldung ist deshalb nicht mehr in der Oberfläche; ob Spotify auf anderem
Weg zurückkommt, ist offen.
