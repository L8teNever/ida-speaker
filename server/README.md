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
Routinen (Handy kommt/geht an einer IDA Station → Geräte, Musik, Display): [`src/routines.rs`](src/routines.rs), gespeichert in
`routines.json` im Datenordner, eingestellt in IDA unter Einstellungen → Lautsprecher → Routinen.
Spotify: Jeder Raum ist ein Gerät in der Spotify-App. Das übernimmt der zweite Container ([`../spotify/`](../spotify/player.sh)),
angemeldet wird in IDA. Port 8090 ist nur für ihn und darf nie veröffentlicht werden. Details: `docs/ESP32-BOARD.md`.
