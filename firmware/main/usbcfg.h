// Einstellungen über das USB-Kabel (z. B. von flash.kulbarts.com direkt nach dem Installieren).
//
// Zeilenprotokoll über USB-Serial-JTAG, parallel zu den Logs. Der Host schickt eine JSON-Zeile:
//   {"cmd":"get"}   → aktuelle Einstellungen und Status (Passwort und Schlüssel nie, nur ob gesetzt)
//   {"cmd":"scan"}  → gefundene WLANs
//   {"cmd":"set","ssid":…,"pass":…,"server":…,"room":…,"token":…}  → speichern und neu starten
//                     (leeres pass/token = unverändert lassen, wie auf der Hotspot-Seite)
//   {"cmd":"reboot"} → Antwort {"type":"reboot","ok":true}, dann Neustart
// Von sich aus schickt das Board "IDA:{"type":"ring",…}" (Zustand des LED-Rings, für das Display am Pi).
// Jede Antwort ist eine Zeile "IDA:{json}". Alles andere auf der Leitung sind Logs.
#pragma once

// Startet den Task. Früh aufrufen (vor dem Setup-Hotspot), damit es auch beim ersten Start geht.
void usbcfg_start(void);

// Ereignis an den Host (Pi), z. B. {"type":"ring",...}: eine Zeile "IDA:{json}". Blockiert nie; ohne Host oder bei
// vollem Puffer geht die Zeile verloren (der Pi bekommt alle 5 s ohnehin den aktuellen Stand).
void usbcfg_event(const char *json);
